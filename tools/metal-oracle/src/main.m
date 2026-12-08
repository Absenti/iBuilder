//
//  main.m — metal-oracle
//
//  Proves, on a Mac (Apple silicon, no iPhone), four claims that nvn_mtl.m
//  wants to rely on:
//
//    A. a depth attachment in MTLStorageModeMemoryless produces bit-identical
//       pixels to one in MTLStorageModePrivate;
//    B. an argument-buffer (bindless, Tier 2) draw produces bit-identical
//       pixels to classic per-draw bindings, from the same MSL source;
//    C. the four "forbidden" memoryless/promotion combinations are really
//       rejected, and where;
//    D. a zeroed (unencoded) argument buffer produces an entry in
//       [commandBuffer logs] under MTL_SHADER_VALIDATION=1;
//    F. a 4x MSAA resolve made by the store of the pass that drew the samples
//       (engine-patches/0542) is byte-identical to the resolve in a pass of
//       its own the engine encodes today, with legacy and Metal 4 encoders;
//       and what Metal refuses around it (a resolve target whose deferred
//       store does not resolve, an sRGB attachment resolved into linear).
//    G. (memless_g.m) engine-patches/0543's own form — Metal 4 encoders, the
//       deferred store, Depth32Float_Stencil8 on both slots, 4x + resolve —
//       is byte-identical to private; a memoryless texture in a residency set
//       is refused;
//    H. (memless_g.m) the private twin's memory: setPurgeableState:Empty
//       frees nothing measurable and is refused at commit when still
//       referenced; releasing the texture frees it.
//
//  Every command buffer is made with -commandBufferWithDescriptor: and
//  MTLCommandBufferErrorOptionEncoderExecutionStatus, and every log entry is
//  printed; tests A/B/D fail on the first entry.
//
//  The driver runs each test in a CHILD process of itself, so that
//  MTL_DEBUG_LAYER_ERROR_MODE=assert (which aborts on a validation error)
//  kills only the offending case and we still get the full report.
//
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include <stdio.h>
#include <stdint.h>
#include <stdarg.h>
#include <string.h>
#include <stdlib.h>
#include <unistd.h>
#include <signal.h>

#define W 64
#define H 64
#define BPR (W * 4)
#define BYTES (BPR * H)
#define NTEX 16

static id<MTLDevice> gDev;
static id<MTLCommandQueue> gQ;
static id<MTLLogState> gLogState;
static NSMutableArray<NSString *> *gLogMessages;
static NSString *gShaderDir;

// ---------------------------------------------------------------- utilities

static void P(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
static void P(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    vprintf(fmt, ap);
    va_end(ap);
    fflush(stdout);
}

static const char *statusName(MTLCommandBufferStatus s) {
    switch (s) {
        case MTLCommandBufferStatusNotEnqueued: return "NotEnqueued";
        case MTLCommandBufferStatusEnqueued:    return "Enqueued";
        case MTLCommandBufferStatusCommitted:   return "Committed";
        case MTLCommandBufferStatusScheduled:   return "Scheduled";
        case MTLCommandBufferStatusCompleted:   return "Completed";
        case MTLCommandBufferStatusError:       return "Error";
        default:                                return "?";
    }
}

static const char *levelName(MTLLogLevel l) {
    switch (l) {
        case MTLLogLevelUndefined: return "Undefined";
        case MTLLogLevelDebug:     return "Debug";
        case MTLLogLevelInfo:      return "Info";
        case MTLLogLevelNotice:    return "Notice";
        case MTLLogLevelError:     return "Error";
        case MTLLogLevelFault:     return "Fault";
        default:                   return "?";
    }
}

static const char *storageName(MTLStorageMode m) {
    switch (m) {
        case MTLStorageModeShared:     return "Shared";
        case MTLStorageModeManaged:    return "Managed";
        case MTLStorageModePrivate:    return "Private";
        case MTLStorageModeMemoryless: return "Memoryless";
        default:                       return "?";
    }
}

static uint64_t fnv1a(const void *buf, size_t n) {
    const uint8_t *p = buf;
    uint64_t h = 0xcbf29ce484222325ull;
    for (size_t i = 0; i < n; i++) { h ^= p[i]; h *= 0x100000001b3ull; }
    return h;
}

static NSUInteger distinctColors(const uint8_t *px) {
    NSMutableSet<NSNumber *> *s = [NSMutableSet set];
    for (int i = 0; i < W * H; i++) {
        uint32_t v; memcpy(&v, px + i * 4, 4);
        [s addObject:@(v)];
        if (s.count > 4096) break;
    }
    return s.count;
}

static void describePixelRun(const char *label, const uint8_t *px) {
    P("    %-12s sha=%016llx distinct_colors=%lu first_px=(%u,%u,%u,%u)\n",
      label, (unsigned long long)fnv1a(px, BYTES), (unsigned long)distinctColors(px),
      px[0], px[1], px[2], px[3]);
}

// ------------------------------------------------------------------- metal

static BOOL initMetal(void) {
    gDev = MTLCreateSystemDefaultDevice();
    if (!gDev) { P("FATAL: no Metal device\n"); return NO; }
    gQ = [gDev newCommandQueue];
    gLogMessages = [NSMutableArray array];

    MTLLogStateDescriptor *ld = [MTLLogStateDescriptor new];
    ld.level = MTLLogLevelDebug;
    ld.bufferSize = 128 * 1024;
    NSError *e = nil;
    if (@available(macOS 15.0, *)) {
        gLogState = [gDev newLogStateWithDescriptor:ld error:&e];
        if (gLogState) {
            [gLogState addLogHandler:^(NSString *sub, NSString *cat, MTLLogLevel lvl, NSString *msg) {
                NSString *line = [NSString stringWithFormat:@"[%s] %@%@%@",
                                  levelName(lvl), sub ? sub : @"",
                                  cat ? @" / " : @"", msg ? msg : @""];
                [gLogMessages addObject:line];
                P("    {logState %s}\n", line.UTF8String);
            }];
        }
    }
    if (!gLogState) {
        P("  (MTLLogState unavailable%s)\n", e ? e.localizedDescription.UTF8String : "");
    }
    return YES;
}

static void printDeviceFacts(void) {
    P("\n== DEVICE ==\n");
    P("  name                     : %s\n", gDev.name.UTF8String);
    P("  registryID               : %llu\n", (unsigned long long)gDev.registryID);
    P("  hasUnifiedMemory         : %d\n", (int)gDev.hasUnifiedMemory);
    P("  argumentBuffersSupport   : %s (raw %lu)\n",
      gDev.argumentBuffersSupport == MTLArgumentBuffersTier2 ? "MTLArgumentBuffersTier2" :
      gDev.argumentBuffersSupport == MTLArgumentBuffersTier1 ? "MTLArgumentBuffersTier1" : "TierNone",
      (unsigned long)gDev.argumentBuffersSupport);
    P("  supportsFamily Apple7    : %d\n", (int)[gDev supportsFamily:MTLGPUFamilyApple7]);
    P("  supportsFamily Apple6    : %d\n", (int)[gDev supportsFamily:MTLGPUFamilyApple6]);
    P("  supportsFamily Apple8    : %d\n", (int)[gDev supportsFamily:MTLGPUFamilyApple8]);
    P("  supportsFamily Apple9    : %d\n", (int)[gDev supportsFamily:MTLGPUFamilyApple9]);
    P("  supportsFamily Mac2      : %d\n", (int)[gDev supportsFamily:MTLGPUFamilyMac2]);
    P("  maxBufferLength          : %llu\n", (unsigned long long)gDev.maxBufferLength);
    P("  maxThreadsPerThreadgroup : %lu x %lu x %lu\n",
      (unsigned long)gDev.maxThreadsPerThreadgroup.width,
      (unsigned long)gDev.maxThreadsPerThreadgroup.height,
      (unsigned long)gDev.maxThreadsPerThreadgroup.depth);
    P("  Apple7 + Tier2 gate      : %s\n",
      ([gDev supportsFamily:MTLGPUFamilyApple7] &&
       gDev.argumentBuffersSupport == MTLArgumentBuffersTier2) ? "OPEN" : "CLOSED");
}

// Every command buffer in this program goes through here.
static id<MTLCommandBuffer> newCB(void) {
    MTLCommandBufferDescriptor *d = [MTLCommandBufferDescriptor new];
    d.errorOptions = MTLCommandBufferErrorOptionEncoderExecutionStatus;
    if (@available(macOS 15.0, *)) { if (gLogState) d.logState = gLogState; }
    return [gQ commandBufferWithDescriptor:d];
}

typedef struct {
    MTLCommandBufferStatus status;
    NSError *error;
    NSUInteger logCount;
    NSUInteger logStateCount;
} CBCheck;

// Commit, wait, and dump status + every log entry.
static CBCheck inspect(id<MTLCommandBuffer> cb) {
    CBCheck r = {0};
    [gLogMessages removeAllObjects];
    [cb commit];
    [cb waitUntilCompleted];

    r.status = cb.status;
    r.error = cb.error;
    P("  status: %s\n", statusName(cb.status));
    if (cb.error) {
        P("  error : code=%ld domain=%s\n         %s\n",
          (long)cb.error.code, cb.error.domain.UTF8String,
          cb.error.localizedDescription.UTF8String);
    } else {
        P("  error : none\n");
    }

    NSUInteger i = 0;
    for (id<MTLFunctionLog> log in cb.logs) {
        i++;
        const char *fn = log.function ? log.function.name.UTF8String : "(none)";
        id<MTLFunctionLogDebugLocation> loc = log.debugLocation;
        NSString *f = loc.URL.path.lastPathComponent;
        P("  [cmdBuf logs] #%lu type=%lu encoder=%s function=%s at %s:%lu\n",
          (unsigned long)i, (unsigned long)log.type,
          log.encoderLabel ? log.encoderLabel.UTF8String : "(none)",
          fn, f ? f.UTF8String : "(no file)",
          (unsigned long)(loc ? loc.line : 0));
        NSString *desc = [log description];
        if (desc.length) P("      description: %s\n", desc.UTF8String);
    }
    r.logCount = i;
    r.logStateCount = gLogMessages.count;
    P("  [cmdBuf logs] count=%lu   logState messages=%lu\n",
      (unsigned long)i, (unsigned long)gLogMessages.count);
    return r;
}

static id<MTLLibrary> loadLib(NSString *name) {
    NSString *path = [gShaderDir stringByAppendingPathComponent:name];
    NSError *e = nil;
    id<MTLLibrary> l = [gDev newLibraryWithFile:path error:&e];
    if (!l) P("FATAL: cannot load %s: %s\n", path.UTF8String, e.localizedDescription.UTF8String);
    return l;
}

static id<MTLTexture> makeColorTarget(void) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:W height:H mipmapped:NO];
    d.mipmapLevelCount = 1;
    d.sampleCount = 1;
    d.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    d.storageMode = MTLStorageModePrivate;
    return [gDev newTextureWithDescriptor:d];
}

// Read back a private color target through a blit (no shader read needed).
static NSData *readback(id<MTLTexture> tex) {
    id<MTLBuffer> buf = [gDev newBufferWithLength:BYTES options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> cb = newCB();
    id<MTLBlitCommandEncoder> b = [cb blitCommandEncoder];
    [b copyFromTexture:tex sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
             sourceSize:MTLSizeMake(W, H, 1)
               toBuffer:buf destinationOffset:0
destinationBytesPerRow:BPR destinationBytesPerImage:BYTES];
    [b endEncoding];
    [cb commit];
    [cb waitUntilCompleted];
    if (cb.status != MTLCommandBufferStatusCompleted)
        P("  (readback blit status=%s)\n", statusName(cb.status));
    return [NSData dataWithBytes:buf.contents length:BYTES];
}

static int compareBytes(NSData *a, NSData *b) {
    if (a.length != b.length) { P("  compare: LENGTH MISMATCH\n"); return -1; }
    int d = memcmp(a.bytes, b.bytes, a.length);
    if (d == 0) {
        P("  compare: memcmp == 0 (bit-identical, %lu bytes)\n", (unsigned long)a.length);
        return 0;
    }
    const uint8_t *pa = a.bytes, *pb = b.bytes;
    NSUInteger n = 0, first = 0;
    for (NSUInteger i = 0; i < a.length; i++) {
        if (pa[i] != pb[i]) { if (!n) first = i; n++; }
    }
    P("  compare: memcmp != 0, %lu differing bytes of %lu; first at %lu (%02x vs %02x)\n",
      (unsigned long)n, (unsigned long)a.length, (unsigned long)first, pa[first], pb[first]);
    return 1;
}

// --------------------------------------------------------------- test A

typedef struct { float x, y, w, h, z, r, g, b, a; } Quad;

// Must match QuadParams in quad.metal: float4 rect + float4 depth.
typedef struct { float rect[4]; float depth[4]; } QuadParamsC;
// Must match StrideParams: 4 x uint32.
typedef struct { uint32_t stripe, count, samplerIdx, pad; } StrideParamsC;

static int buildScene(int scene, Quad *q) {
    int n = 0;
    if (scene == 0) {
        // near/far interleave, including draws that must fail the depth test
        q[n++] = (Quad){0.00f, 0.00f, 1.00f, 1.00f, 0.90f, 0.10f, 0.20f, 0.30f, 1};
        q[n++] = (Quad){0.25f, 0.25f, 0.50f, 0.50f, 0.50f, 0.90f, 0.10f, 0.10f, 1};
        q[n++] = (Quad){0.10f, 0.10f, 0.80f, 0.80f, 0.70f, 0.10f, 0.90f, 0.10f, 1};
        q[n++] = (Quad){0.00f, 0.00f, 1.00f, 1.00f, 0.95f, 0.50f, 0.50f, 0.50f, 1}; // all fail
        q[n++] = (Quad){0.40f, 0.40f, 0.20f, 0.20f, 0.55f, 0.90f, 0.90f, 0.10f, 1}; // fails vs 0.50
    } else if (scene == 1) {
        // 8x8 grid of 8x8 px quads with per-cell pseudo-random depth
        for (int j = 0; j < 8; j++) {
            for (int i = 0; i < 8; i++) {
                float z = 0.05f + 0.90f * (float)((i * 37 + j * 61 + 7) % 97) / 96.0f;
                q[n++] = (Quad){i / 8.0f, j / 8.0f, 1 / 8.0f, 1 / 8.0f, z,
                                (i * 32) / 255.0f, (j * 32) / 255.0f, ((i ^ j) * 30) / 255.0f, 1};
            }
        }
    } else {
        // back-to-front: every later draw is nearer and must fail the test
        for (int i = 0; i < 6; i++) {
            float z = 0.95f - 0.14f * (float)i;
            q[n++] = (Quad){0.05f * i, 0.05f * i, 1.0f - 0.10f * i, 1.0f - 0.10f * i, z,
                            (i * 40) / 255.0f, 1.0f - (i * 40) / 255.0f, 0.4f, 1};
        }
    }
    return n;
}

typedef struct { BOOL created; CBCheck cb; NSData *px; } SceneResult;

static SceneResult renderDepthScene(int scene, BOOL memoryless) {
    SceneResult res = {0};

    id<MTLTexture> color = makeColorTarget();

    MTLTextureDescriptor *dd = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float width:W height:H mipmapped:NO];
    dd.mipmapLevelCount = 1;
    dd.sampleCount = 1;
    dd.usage = MTLTextureUsageRenderTarget;
    dd.storageMode = memoryless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
    id<MTLTexture> depth = [gDev newTextureWithDescriptor:dd];

    P("  depth: storage=%s mip=%lu usage=RenderTarget -> %s\n",
      storageName(dd.storageMode), (unsigned long)dd.mipmapLevelCount,
      depth ? "created" : "NIL (creation rejected)");
    if (!depth || !color) return res;
    res.created = YES;

    id<MTLLibrary> lib = loadLib(@"quad_classic.metallib");
    if (!lib) return res;

    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [lib newFunctionWithName:@"vs_quad"];
    pd.fragmentFunction = [lib newFunctionWithName:@"fs_solid"];
    pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    pd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
    NSError *e = nil;
    id<MTLRenderPipelineState> pso = [gDev newRenderPipelineStateWithDescriptor:pd error:&e];
    if (!pso) { P("  pipeline failed: %s\n", e.localizedDescription.UTF8String); return res; }

    MTLDepthStencilDescriptor *dsd = [MTLDepthStencilDescriptor new];
    dsd.depthCompareFunction = MTLCompareFunctionLess;
    dsd.depthWriteEnabled = YES;
    id<MTLDepthStencilState> dss = [gDev newDepthStencilStateWithDescriptor:dsd];

    id<MTLCommandBuffer> cb = newCB();
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = color;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
    rp.depthAttachment.texture = depth;
    rp.depthAttachment.loadAction = MTLLoadActionClear;
    rp.depthAttachment.clearDepth = 1.0;
    rp.depthAttachment.storeAction = memoryless ? MTLStoreActionDontCare : MTLStoreActionStore;

    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pso];
    [enc setDepthStencilState:dss];
    [enc setCullMode:MTLCullModeNone];

    Quad quads[80];
    int n = buildScene(scene, quads);
    for (int i = 0; i < n; i++) {
        Quad qq = quads[i];
        QuadParamsC vp = {{qq.x, qq.y, qq.w, qq.h}, {qq.z, 0, 0, 0}};
        float col[4] = {qq.r, qq.g, qq.b, qq.a};
        [enc setVertexBytes:&vp length:sizeof(vp) atIndex:0];
        [enc setFragmentBytes:col length:sizeof(col) atIndex:1];
        [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
    }
    [enc endEncoding];
    res.cb = inspect(cb);
    res.px = readback(color);
    return res;
}

static int testA(void) {
    P("\n== TEST A: memoryless depth vs private depth, bit-exact ==\n");
    P("  3 scenes, depth compare Less + depth write, 64x64 RGBA8Unorm color, no MSAA\n");
    int failures = 0;
    for (int scene = 0; scene < 3; scene++) {
        Quad q[80];
        int n = buildScene(scene, q);
        P("  --- scene %d (%d quads) ---\n", scene, n);
        P("  [private]\n");
        SceneResult a = renderDepthScene(scene, NO);
        P("  [memoryless]\n");
        SceneResult b = renderDepthScene(scene, YES);
        if (!a.created || !b.created) {
            P("  RESULT: NOT EXECUTABLE (a depth texture could not be created)\n");
            P("RESULT|A_s%d|NOT_EXECUTABLE|depth texture creation failed\n", scene);
            failures++;
            continue;
        }
        describePixelRun("private", a.px.bytes);
        describePixelRun("memoryless", b.px.bytes);
        int d = compareBytes(a.px, b.px);
        int bad = (d != 0);
        if (a.cb.logCount || b.cb.logCount || a.cb.logStateCount || b.cb.logStateCount) bad = 1;
        if (a.cb.status != MTLCommandBufferStatusCompleted ||
            b.cb.status != MTLCommandBufferStatusCompleted) bad = 1;
        if (distinctColors(a.px.bytes) < 3) {
            P("  WARNING: private render is nearly blank (%lu colors) - test is weak\n",
              (unsigned long)distinctColors(a.px.bytes));
            bad = 1;
        }
        P("  RESULT: %s\n", bad ? "FAIL" : "PASS (bit-identical, no cb error, no log entry)");
        P("RESULT|A_s%d|%s|diff=%d logP=%lu logM=%lu\n", scene, bad ? "FAIL" : "PASS", d,
          (unsigned long)(a.cb.logCount + a.cb.logStateCount),
          (unsigned long)(b.cb.logCount + b.cb.logStateCount));
        failures += bad;
    }
    return failures ? 1 : 0;
}

// ------------------------------------------------- test A2: MSAA4 combo

// The configuration nvn_mtl.m actually wants: 4x MSAA with colour AND depth
// memoryless, resolved out. Compared against the all-private twin.
static SceneResult renderMsaaScene(BOOL memoryless, int scene) {
    SceneResult res = {0};
    id<MTLTexture> resolve = makeColorTarget();

    MTLTextureDescriptor *cd = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:W height:H mipmapped:NO];
    cd.textureType = MTLTextureType2DMultisample;
    cd.sampleCount = 4;
    cd.mipmapLevelCount = 1;
    cd.usage = MTLTextureUsageRenderTarget;
    cd.storageMode = memoryless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
    id<MTLTexture> color = [gDev newTextureWithDescriptor:cd];

    MTLTextureDescriptor *dd = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float width:W height:H mipmapped:NO];
    dd.textureType = MTLTextureType2DMultisample;
    dd.sampleCount = 4;
    dd.mipmapLevelCount = 1;
    dd.usage = MTLTextureUsageRenderTarget;
    dd.storageMode = memoryless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
    id<MTLTexture> depth = [gDev newTextureWithDescriptor:dd];

    P("  4x color=%s depth=%s -> %s\n",
      storageName(cd.storageMode), storageName(dd.storageMode),
      (color && depth && resolve) ? "created" : "NIL (creation rejected)");
    if (!color || !depth || !resolve) return res;
    res.created = YES;

    id<MTLLibrary> lib = loadLib(@"quad_classic.metallib");
    if (!lib) return res;
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [lib newFunctionWithName:@"vs_quad"];
    pd.fragmentFunction = [lib newFunctionWithName:@"fs_solid"];
    pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    pd.rasterSampleCount = 4;
    pd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
    NSError *e = nil;
    id<MTLRenderPipelineState> pso = [gDev newRenderPipelineStateWithDescriptor:pd error:&e];
    if (!pso) { P("  pipeline failed: %s\n", e.localizedDescription.UTF8String); return res; }

    MTLDepthStencilDescriptor *dsd = [MTLDepthStencilDescriptor new];
    dsd.depthCompareFunction = MTLCompareFunctionLess;
    dsd.depthWriteEnabled = YES;
    id<MTLDepthStencilState> dss = [gDev newDepthStencilStateWithDescriptor:dsd];

    id<MTLCommandBuffer> cb = newCB();
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = color;
    rp.colorAttachments[0].resolveTexture = resolve;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
    rp.colorAttachments[0].storeAction = memoryless ? MTLStoreActionMultisampleResolve
                                                    : MTLStoreActionStoreAndMultisampleResolve;
    rp.depthAttachment.texture = depth;
    rp.depthAttachment.loadAction = MTLLoadActionClear;
    rp.depthAttachment.clearDepth = 1.0;
    rp.depthAttachment.storeAction = memoryless ? MTLStoreActionDontCare : MTLStoreActionStore;

    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pso];
    [enc setDepthStencilState:dss];
    [enc setCullMode:MTLCullModeNone];

    Quad quads[80];
    int n = buildScene(scene, quads);
    for (int i = 0; i < n; i++) {
        Quad qq = quads[i];
        QuadParamsC vp = {{qq.x, qq.y, qq.w, qq.h}, {qq.z, 0, 0, 0}};
        float col[4] = {qq.r, qq.g, qq.b, qq.a};
        [enc setVertexBytes:&vp length:sizeof(vp) atIndex:0];
        [enc setFragmentBytes:col length:sizeof(col) atIndex:1];
        [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
    }
    [enc endEncoding];
    res.cb = inspect(cb);
    res.px = readback(resolve);
    return res;
}

static int testA2(void) {
    P("\n== TEST A2: 4x MSAA, memoryless colour+depth (MultisampleResolve) vs private twin ==\n");
    int failures = 0;
    for (int scene = 0; scene < 3; scene++) {
        P("  --- scene %d ---\n  [private]\n", scene);
        SceneResult a = renderMsaaScene(NO, scene);
        P("  [memoryless]\n");
        SceneResult b = renderMsaaScene(YES, scene);
        if (!a.created || !b.created) {
            P("RESULT|A2_s%d|NOT_EXECUTABLE|creation failed\n", scene);
            failures++;
            continue;
        }
        describePixelRun("private", a.px.bytes);
        describePixelRun("memoryless", b.px.bytes);
        int d = compareBytes(a.px, b.px);
        int bad = (d != 0) || a.cb.logCount || b.cb.logCount ||
                  a.cb.logStateCount || b.cb.logStateCount ||
                  a.cb.status != MTLCommandBufferStatusCompleted ||
                  b.cb.status != MTLCommandBufferStatusCompleted;
        P("  RESULT: %s\n", bad ? "FAIL" : "PASS (bit-identical, no cb error, no log entry)");
        P("RESULT|A2_s%d|%s|diff=%d\n", scene, bad ? "FAIL" : "PASS", d);
        failures += bad;
    }
    return failures ? 1 : 0;
}

// --------------------------------------------------------------- test B

static id<MTLTexture> makeStripeTexture(int i) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:8 height:8 mipmapped:NO];
    d.usage = MTLTextureUsageShaderRead;
    d.storageMode = MTLStorageModeShared;
    id<MTLTexture> t = [gDev newTextureWithDescriptor:d];
    uint8_t px[8 * 8 * 4];
    for (int y = 0; y < 8; y++) {
        for (int x = 0; x < 8; x++) {
            uint8_t *p = px + (y * 8 + x) * 4;
            p[0] = (uint8_t)((x * 32 + i * 7) & 0xff);
            p[1] = (uint8_t)((y * 36 + i * 11) & 0xff);
            p[2] = (uint8_t)((((x ^ y) * 16) + i * 5) & 0xff);
            p[3] = 255;
        }
    }
    [t replaceRegion:MTLRegionMake2D(0, 0, 8, 8) mipmapLevel:0 withBytes:px bytesPerRow:8 * 4];
    return t;
}

static id<MTLSamplerState> makeSampler(BOOL linear) {
    MTLSamplerDescriptor *d = [MTLSamplerDescriptor new];
    d.minFilter = d.magFilter = linear ? MTLSamplerMinMagFilterLinear : MTLSamplerMinMagFilterNearest;
    d.sAddressMode = d.tAddressMode = linear ? MTLSamplerAddressModeRepeat
                                             : MTLSamplerAddressModeClampToEdge;
    d.mipFilter = MTLSamplerMipFilterNotMipmapped;
    d.supportArgumentBuffers = YES;   // required to reference it from an argument buffer
    return [gDev newSamplerStateWithDescriptor:d];
}

static const char *bindingTypeName(MTLBindingType t) {
    switch (t) {
        case MTLBindingTypeBuffer: return "buffer";
        case MTLBindingTypeTexture: return "texture";
        case MTLBindingTypeSampler: return "sampler";
        case MTLBindingTypeThreadgroupMemory: return "threadgroup";
        default: return "other";
    }
}

// Fragment bindings, as the compiler sees them: this is where the argument
// buffer layout and the resource index space become visible.
static void dumpFragmentBindings(MTLRenderPipelineReflection *refl) {
    if (!refl) { P("  (no pipeline reflection)\n"); return; }
    for (id<MTLBinding> b in refl.fragmentBindings) {
        P("  binding index=%lu name=%s type=%s argbuf=%d",
          (unsigned long)b.index, b.name.UTF8String, bindingTypeName(b.type), (int)b.argument);
        if (b.type == MTLBindingTypeBuffer)
            P(" dataSize=%lu", (unsigned long)((id<MTLBufferBinding>)b).bufferDataSize);
        P("\n");
        if (b.type == MTLBindingTypeBuffer) {
            MTLStructType *st = ((id<MTLBufferBinding>)b).bufferStructType;
            for (MTLStructMember *m in st.members) {
                P("    member %-12s offset=%-4lu dataType=%lu", m.name.UTF8String,
                  (unsigned long)m.offset, (unsigned long)m.dataType);
                if (m.dataType == MTLDataTypeArray) {
                    MTLArrayType *at = m.arrayType;
                    P(" arrayLength=%lu elementType=%lu", (unsigned long)at.arrayLength,
                      (unsigned long)at.elementType);
                }
                P("\n");
            }
        }
    }
}

static id<MTLArgumentEncoder> encoderForFragmentBuffer(MTLRenderPipelineReflection *refl,
                                                       NSUInteger index) {
    if (!refl) return nil;
    for (id<MTLBinding> b in refl.fragmentBindings)
        if (b.type == MTLBindingTypeBuffer && b.index == index)
            return [gDev newArgumentEncoderWithBufferBinding:(id<MTLBufferBinding>)b];
    return nil;
}

// Explicit layout for ABArgs { texture2d<float> t[16]; sampler s[2]; },
// index space shared across resource types: textures 0..15, samplers 16..17.
static id<MTLArgumentEncoder> makeStripeEncoder(void) {
    MTLArgumentDescriptor *dt = [MTLArgumentDescriptor argumentDescriptor];
    dt.dataType = MTLDataTypeTexture;
    dt.index = 0;
    dt.arrayLength = NTEX;
    dt.access = MTLArgumentAccessReadOnly;
    dt.textureType = MTLTextureType2D;
    MTLArgumentDescriptor *ds = [MTLArgumentDescriptor argumentDescriptor];
    ds.dataType = MTLDataTypeSampler;
    ds.index = NTEX;
    ds.arrayLength = 2;
    ds.access = MTLArgumentAccessReadOnly;
    return [gDev newArgumentEncoderWithArguments:@[dt, ds]];
}

static NSData *renderStripes(BOOL useAB, NSString *which, CBCheck *out) {
    id<MTLTexture> color = makeColorTarget();
    id<MTLLibrary> lib = loadLib(useAB ? @"quad_ab.metallib" : @"quad_classic.metallib");
    if (!lib) return nil;

    id<MTLFunction> fs = [lib newFunctionWithName:@"fs_stripe"];
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [lib newFunctionWithName:@"vs_quad"];
    pd.fragmentFunction = fs;
    pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    NSError *e = nil;
    MTLRenderPipelineReflection *refl = nil;
    id<MTLRenderPipelineState> pso =
        [gDev newRenderPipelineStateWithDescriptor:pd
                                           options:(MTLPipelineOptionBindingInfo |
                                                    MTLPipelineOptionBufferTypeInfo)
                                        reflection:&refl error:&e];
    if (!pso) { P("  pipeline (%s) failed: %s\n", which.UTF8String, e.localizedDescription.UTF8String); return nil; }
    dumpFragmentBindings(refl);

    id<MTLTexture> tex[NTEX];
    for (int i = 0; i < NTEX; i++) tex[i] = makeStripeTexture(i);
    id<MTLSamplerState> smp[2] = { makeSampler(NO), makeSampler(YES) };

    id<MTLBuffer> abBuffer = nil;
    if (useAB) {
        // The binding-derived encoder is what the docs point at, but it
        // under-reports arrays on this OS; ask it, then build the layout
        // explicitly with the array lengths we know.
        id<MTLArgumentEncoder> aeBind = encoderForFragmentBuffer(refl, 0);
        NSUInteger structSize = 0;
        for (id<MTLBinding> b in refl.fragmentBindings)
            if (b.type == MTLBindingTypeBuffer && b.index == 0)
                structSize = ((id<MTLBufferBinding>)b).bufferDataSize;
        P("  encoder(newArgumentEncoderWithBufferBinding:) encodedLength=%lu"
          " vs reflection struct size=%lu%s\n",
          (unsigned long)aeBind.encodedLength, (unsigned long)structSize,
          aeBind.encodedLength == structSize ? " (agree)" : "  <-- DISAGREE: arrays lost");

        id<MTLArgumentEncoder> ae = makeStripeEncoder();
        if (!ae) { P("  newArgumentEncoderWithArguments: -> nil\n"); return nil; }
        P("  encoder(explicit descriptors) encodedLength=%lu alignment=%lu\n",
          (unsigned long)ae.encodedLength, (unsigned long)ae.alignment);
        abBuffer = [gDev newBufferWithLength:ae.encodedLength
                                     options:MTLResourceStorageModeShared];
        [ae setArgumentBuffer:abBuffer offset:0];
        for (int i = 0; i < NTEX; i++)
            [ae setTexture:tex[i] atIndex:(NSUInteger)i];
        for (int i = 0; i < 2; i++)
            [ae setSamplerState:smp[i] atIndex:(NSUInteger)(NTEX + i)];
        P("  argument buffer: %lu bytes; textures[0..%d] samplers[%d..%d] (Tier 2 dynamic index)\n",
          (unsigned long)ae.encodedLength, NTEX - 1, NTEX, NTEX + 1);
        if (getenv("ORACLE_AB_DEBUG")) {
            const uint64_t *w = abBuffer.contents;
            for (NSUInteger k = 0; k * 8 + 8 <= ae.encodedLength; k++)
                P("    ab off=%3lu id=%llu\n", (unsigned long)(k * 8), (unsigned long long)w[k]);
        }
    }

    id<MTLCommandBuffer> cb = newCB();
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = color;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);

    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    if (!enc) P("  [diag] encoder NIL color=%p ab=%p\n", (__bridge void *)color, (__bridge void *)abBuffer);
    [enc setRenderPipelineState:pso];
    [enc setCullMode:MTLCullModeNone];

    QuadParamsC vp = {{0, 0, 1, 1}, {0.5f, 0, 0, 0}};
    [enc setVertexBytes:&vp length:sizeof(vp) atIndex:0];

    if (useAB) {
        [enc useResource:abBuffer usage:MTLResourceUsageRead];
        for (int i = 0; i < NTEX; i++) [enc useResource:tex[i] usage:MTLResourceUsageRead];
        [enc setFragmentBuffer:abBuffer offset:0 atIndex:0];
        StrideParamsC sp = { 0, NTEX, 0, 0 };
        [enc setFragmentBytes:&sp length:sizeof(sp) atIndex:1];
        [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
        P("  draws: 1 (dynamic index into the argument-buffer arrays)\n");
    } else {
        for (int i = 0; i < NTEX; i++) {
            [enc setScissorRect:(MTLScissorRect){ (NSUInteger)(i * 4), 0, 4, H }];
            [enc setFragmentTexture:tex[i] atIndex:0];
            [enc setFragmentSamplerState:smp[i & 1] atIndex:0];
            StrideParamsC sp = { (uint32_t)i, NTEX, (uint32_t)(i & 1), 0 };
            [enc setFragmentBytes:&sp length:sizeof(sp) atIndex:1];
            [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
        }
        P("  draws: %d (one texture + one sampler per draw, scissored per stripe)\n", NTEX);
    }
    [enc endEncoding];
    *out = inspect(cb);
    return readback(color);
}

static int testB(void) {
    P("\n== TEST B: bindless argument buffer (Tier 2) vs classic bindings, bit-exact ==\n");
    P("  same MSL source (quad.metal) compiled -DUSE_AB=0 and -DUSE_AB=1\n");
    P("  [classic]\n");
    CBCheck ca = {0};
    NSData *a = renderStripes(NO, @"classic", &ca);
    P("  [argument buffer]\n");
    CBCheck cb = {0};
    NSData *b = renderStripes(YES, @"argument buffer", &cb);
    if (!a || !b) { P("RESULT|B|NOT_EXECUTABLE|\n"); return 1; }

    describePixelRun("classic", a.bytes);
    describePixelRun("argumentbuf", b.bytes);
    int d = compareBytes(a, b);
    int bad = (d != 0) || ca.logCount || cb.logCount || ca.logStateCount || cb.logStateCount;
    if (ca.status != MTLCommandBufferStatusCompleted || cb.status != MTLCommandBufferStatusCompleted) bad = 1;
    if (distinctColors(b.bytes) < 16) {
        P("  WARNING: argument-buffer render has only %lu colors (bindings likely wrong)\n",
          (unsigned long)distinctColors(b.bytes));
        bad = 1;
    }
    P("  RESULT: %s\n", bad ? "FAIL" : "PASS (bit-identical, no cb error, no log entry)");
    P("RESULT|B|%s|diff=%d logClassic=%lu logAB=%lu\n", bad ? "FAIL" : "PASS", d,
      (unsigned long)(ca.logCount + ca.logStateCount),
      (unsigned long)(cb.logCount + cb.logStateCount));
    return bad ? 1 : 0;
}

// --------------------------------------------------------------- test C

typedef struct {
    const char *ident;
    const char *what;
    BOOL colorMSAA;
    BOOL colorMemoryless;
    BOOL colorShaderRead;
    BOOL withResolve;
    MTLStoreAction colorStore;
    BOOL hasDepth;
    BOOL depthMemoryless;
    NSUInteger mipLevels;
    MTLLoadAction depthLoad;
    MTLStoreAction depthStore;
} CaseSpec;

static const CaseSpec kCases[] = {
    // --- required by the brief
    {"C_a",  "memoryless depth, mipmapLevelCount=2, Clear/DontCare",
     NO, NO, NO, NO, MTLStoreActionStore,
     YES, YES, 2, MTLLoadActionClear, MTLStoreActionDontCare},
    {"C_b",  "memoryless depth, loadAction=Load, DontCare",
     NO, NO, NO, NO, MTLStoreActionStore,
     YES, YES, 1, MTLLoadActionLoad, MTLStoreActionDontCare},
    {"C_c",  "memoryless depth, loadAction=Clear, storeAction=Store",
     NO, NO, NO, NO, MTLStoreActionStore,
     YES, YES, 1, MTLLoadActionClear, MTLStoreActionStore},
    {"C_d",  "memoryless MSAA4 color, StoreAndMultisampleResolve, resolveTexture=nil",
     YES, YES, NO, NO, MTLStoreActionStoreAndMultisampleResolve,
     NO, NO, 1, MTLLoadActionClear, MTLStoreActionDontCare},
    // --- controls: same shape with Private, or with the resolve texture present
    {"C_a2", "CONTROL private depth, mipmapLevelCount=2, Clear/Store",
     NO, NO, NO, NO, MTLStoreActionStore,
     YES, NO, 2, MTLLoadActionClear, MTLStoreActionStore},
    {"C_b2", "CONTROL private depth, loadAction=Load, Store",
     NO, NO, NO, NO, MTLStoreActionStore,
     YES, NO, 1, MTLLoadActionLoad, MTLStoreActionStore},
    {"C_c2", "CONTROL private depth, Clear, storeAction=Store",
     NO, NO, NO, NO, MTLStoreActionStore,
     YES, NO, 1, MTLLoadActionClear, MTLStoreActionStore},
    {"C_d2", "CONTROL memoryless MSAA4 color, StoreAndMultisampleResolve, resolveTexture set",
     YES, YES, NO, YES, MTLStoreActionStoreAndMultisampleResolve,
     NO, NO, 1, MTLLoadActionClear, MTLStoreActionDontCare},
    {"C_d3", "CONTROL memoryless MSAA4 color, MultisampleResolve, resolveTexture set",
     YES, YES, NO, YES, MTLStoreActionMultisampleResolve,
     NO, NO, 1, MTLLoadActionClear, MTLStoreActionDontCare},
    {"C_d4", "CONTROL memoryless MSAA4 color, MultisampleResolve, resolveTexture=nil",
     YES, YES, NO, NO, MTLStoreActionMultisampleResolve,
     NO, NO, 1, MTLLoadActionClear, MTLStoreActionDontCare},
    // --- extra: does memoryless also refuse ShaderRead? (store action kept legal)
    {"C_e",  "EXTRA memoryless color, usage=RenderTarget|ShaderRead, Clear/DontCare",
     NO, YES, YES, NO, MTLStoreActionDontCare,
     NO, NO, 1, MTLLoadActionClear, MTLStoreActionDontCare},
};

static int runCase(const char *ident) {
    const CaseSpec *spec = NULL;
    for (size_t i = 0; i < sizeof(kCases) / sizeof(kCases[0]); i++)
        if (!strcmp(kCases[i].ident, ident)) spec = &kCases[i];
    if (!spec) { P("unknown case %s\n", ident); return 2; }

    P("\n== TEST %s: %s ==\n", spec->ident, spec->what);

    MTLTextureDescriptor *cd = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:W height:H mipmapped:NO];
    cd.mipmapLevelCount = 1;
    cd.sampleCount = spec->colorMSAA ? 4 : 1;
    if (spec->colorMSAA) cd.textureType = MTLTextureType2DMultisample;
    cd.usage = MTLTextureUsageRenderTarget |
               (spec->colorShaderRead ? MTLTextureUsageShaderRead : 0);
    cd.storageMode = spec->colorMemoryless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
    P("  color descriptor : %lux%lu type=%lu sampleCount=%lu mip=%lu usage=%lu storage=%s\n",
      (unsigned long)cd.width, (unsigned long)cd.height, (unsigned long)cd.textureType,
      (unsigned long)cd.sampleCount, (unsigned long)cd.mipmapLevelCount,
      (unsigned long)cd.usage, storageName(cd.storageMode));

    id<MTLTexture> color = [gDev newTextureWithDescriptor:cd];
    P("  color creation   : %s\n", color ? "OK" : "NIL (rejected)");
    if (!color) {
        P("  OUTCOME: rejected at texture creation\n");
        P("RESULT|%s|REJECTED_CREATE|newTextureWithDescriptor: returned nil\n", spec->ident);
        return 0;
    }

    id<MTLTexture> resolve = nil;
    if (spec->colorMSAA) {
        resolve = makeColorTarget();
        P("  resolve texture  : %s\n", resolve ? "created (64x64, 1 sample)" : "NIL");
    }

    id<MTLTexture> depth = nil;
    if (spec->hasDepth) {
        MTLTextureDescriptor *dd = [MTLTextureDescriptor
            texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float width:W height:H mipmapped:NO];
        dd.mipmapLevelCount = spec->mipLevels;
        dd.sampleCount = 1;
        dd.usage = MTLTextureUsageRenderTarget;
        dd.storageMode = spec->depthMemoryless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
        P("  depth descriptor : %lux%lu mip=%lu storage=%s\n",
          (unsigned long)dd.width, (unsigned long)dd.height,
          (unsigned long)dd.mipmapLevelCount, storageName(dd.storageMode));
        depth = [gDev newTextureWithDescriptor:dd];
        P("  depth creation   : %s\n", depth ? "OK" : "NIL (rejected)");
        if (!depth) {
            P("  OUTCOME: rejected at texture creation\n");
            P("RESULT|%s|REJECTED_CREATE|depth texture creation returned nil\n", spec->ident);
            return 0;
        }
    }

    id<MTLLibrary> lib = loadLib(@"quad_classic.metallib");
    if (!lib) return 2;
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [lib newFunctionWithName:@"vs_quad"];
    pd.fragmentFunction = [lib newFunctionWithName:@"fs_solid"];
    pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    pd.rasterSampleCount = spec->colorMSAA ? 4 : 1;
    if (spec->hasDepth) pd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
    NSError *e = nil;
    id<MTLRenderPipelineState> pso = [gDev newRenderPipelineStateWithDescriptor:pd error:&e];
    if (!pso) { P("  pipeline failed: %s\n", e.localizedDescription.UTF8String); return 2; }

    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = color;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0.2, 0.4, 0.6, 1);
    rp.colorAttachments[0].storeAction = spec->colorStore;
    if (spec->colorMSAA) {
        rp.colorAttachments[0].resolveTexture = spec->withResolve ? resolve : nil;
        P("  color storeAction: %s, resolveTexture=%s\n",
          spec->colorStore == MTLStoreActionMultisampleResolve ? "MultisampleResolve"
                                                              : "StoreAndMultisampleResolve",
          rp.colorAttachments[0].resolveTexture ? "set" : "nil");
    }
    if (depth) {
        rp.depthAttachment.texture = depth;
        rp.depthAttachment.loadAction = spec->depthLoad;
        rp.depthAttachment.clearDepth = 1.0;
        rp.depthAttachment.storeAction = spec->depthStore;
        P("  depth load/store : %s / %s\n",
          spec->depthLoad == MTLLoadActionLoad ? "Load" : "Clear",
          spec->depthStore == MTLStoreActionStore ? "Store" : "DontCare");
    }

    P("  encoding...\n");
    id<MTLCommandBuffer> cb = newCB();
    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    if (!enc) {
        P("  OUTCOME: renderCommandEncoderWithDescriptor: returned nil\n");
        P("RESULT|%s|REJECTED_ENCODE|render encoder nil\n", spec->ident);
        return 0;
    }
    P("  encoder created  : OK\n");
    [enc setRenderPipelineState:pso];
    QuadParamsC vp = {{0.1f, 0.1f, 0.8f, 0.8f}, {0.5f, 0, 0, 0}};
    float col[4] = {1, 0.5f, 0, 1};
    [enc setVertexBytes:&vp length:sizeof(vp) atIndex:0];
    [enc setFragmentBytes:col length:sizeof(col) atIndex:1];
    [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
    [enc endEncoding];

    CBCheck chk = inspect(cb);
    BOOL bad = (chk.status != MTLCommandBufferStatusCompleted) || chk.error != nil ||
               chk.logCount > 0 || chk.logStateCount > 0;
    P("  OUTCOME: %s\n", bad ? "VALIDATION_ERROR / command buffer error"
                              : "ACCEPTED, no error, no log");
    P("RESULT|%s|%s|status=%s logs=%lu logState=%lu err=%s\n",
      spec->ident, bad ? "VALIDATION_ERROR" : "ACCEPTED_CLEAN", statusName(chk.status),
      (unsigned long)chk.logCount, (unsigned long)chk.logStateCount,
      chk.error ? chk.error.localizedDescription.UTF8String : "none");
    return 0;
}

// ------------------------------------------- test C extras: blit read-back

// A memoryless texture has no backing storage, so reading it back (blit copy
// out, or sampling it) is the other half of the rule nvn_mtl.m needs.
static int runBlitReadCase(BOOL memoryless) {
    const char *ident = memoryless ? "C_f" : "C_f2";
    P("\n== TEST %s: blit copy OUT of a %s color texture ==\n", ident,
      memoryless ? "memoryless" : "private (control)");

    MTLTextureDescriptor *d = [MTLTextureDescriptor
        texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:W height:H mipmapped:NO];
    d.mipmapLevelCount = 1;
    d.usage = MTLTextureUsageRenderTarget;
    d.storageMode = memoryless ? MTLStorageModeMemoryless : MTLStorageModePrivate;
    id<MTLTexture> t = [gDev newTextureWithDescriptor:d];
    P("  texture creation: %s (storage=%s usage=RenderTarget)\n",
      t ? "OK" : "NIL", storageName(d.storageMode));
    if (!t) {
        P("RESULT|%s|REJECTED_CREATE|creation returned nil\n", ident);
        return 0;
    }

    id<MTLBuffer> buf = [gDev newBufferWithLength:BYTES options:MTLResourceStorageModeShared];
    id<MTLCommandBuffer> cb = newCB();
    id<MTLBlitCommandEncoder> b = [cb blitCommandEncoder];
    [b copyFromTexture:t sourceSlice:0 sourceLevel:0 sourceOrigin:MTLOriginMake(0, 0, 0)
            sourceSize:MTLSizeMake(W, H, 1) toBuffer:buf destinationOffset:0
destinationBytesPerRow:BPR destinationBytesPerImage:BYTES];
    [b endEncoding];

    CBCheck chk = inspect(cb);
    BOOL bad = (chk.status != MTLCommandBufferStatusCompleted) || chk.error != nil ||
               chk.logCount > 0 || chk.logStateCount > 0;
    P("  OUTCOME: %s\n", bad ? "VALIDATION_ERROR" : "ACCEPTED, no error, no log");
    P("RESULT|%s|%s|status=%s logs=%lu logState=%lu err=%s\n", ident,
      bad ? "VALIDATION_ERROR" : "ACCEPTED_CLEAN", statusName(chk.status),
      (unsigned long)chk.logCount, (unsigned long)chk.logStateCount,
      chk.error ? chk.error.localizedDescription.UTF8String : "none");
    return 0;
}

// --------------------------------------------------------------- test D
static int testD(void) {
    P("\n== TEST D: zeroed argument buffer (null resourceID) ==\n");
    id<MTLTexture> color = makeColorTarget();
    id<MTLLibrary> lib = loadLib(@"quad_ab.metallib");
    if (!lib) return 2;
    id<MTLFunction> fs = [lib newFunctionWithName:@"fs_stripe"];
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [lib newFunctionWithName:@"vs_quad"];
    pd.fragmentFunction = fs;
    pd.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    NSError *e = nil;
    MTLRenderPipelineReflection *refl = nil;
    id<MTLRenderPipelineState> pso =
        [gDev newRenderPipelineStateWithDescriptor:pd
                                           options:(MTLPipelineOptionBindingInfo |
                                                    MTLPipelineOptionBufferTypeInfo)
                                        reflection:&refl error:&e];
    if (!pso) { P("  pipeline failed: %s\n", e.localizedDescription.UTF8String); return 2; }
    dumpFragmentBindings(refl);

    id<MTLArgumentEncoder> ae = makeStripeEncoder();
    id<MTLBuffer> ab = nil;
    if (ae) {
        ab = [gDev newBufferWithLength:ae.encodedLength options:MTLResourceStorageModeShared];
        memset(ab.contents, 0, ae.encodedLength);
        P("  argument buffer: %lu bytes, all zero (setTexture:/setSamplerState: never called)\n",
          (unsigned long)ae.encodedLength);
    } else {
        P("  no argument encoder; using a bare zeroed 4096-byte buffer\n");
        ab = [gDev newBufferWithLength:4096 options:MTLResourceStorageModeShared];
        memset(ab.contents, 0, 4096);
    }

    id<MTLCommandBuffer> cb = newCB();
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = color;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pso];
    QuadParamsC vp = {{0, 0, 1, 1}, {0.5f, 0, 0, 0}};
    StrideParamsC sp = { 0, NTEX, 0, 0 };
    [enc setVertexBytes:&vp length:sizeof(vp) atIndex:0];
    [enc setFragmentBuffer:ab offset:0 atIndex:0];
    [enc setFragmentBytes:&sp length:sizeof(sp) atIndex:1];
    [enc drawPrimitives:MTLPrimitiveTypeTriangleStrip vertexStart:0 vertexCount:4];
    [enc endEncoding];

    CBCheck chk = inspect(cb);
    NSData *px = readback(color);
    describePixelRun("output", px.bytes);

    NSUInteger entries = chk.logCount + chk.logStateCount;
    P("  OUTCOME: %s\n", entries ? "LOG ENTRY PRESENT" : "NO LOG ENTRY (silent)");
    P("  note: status=%s; the brief expects a log entry, not necessarily a failed status\n",
      statusName(chk.status));
    P("RESULT|D|%s|logs=%lu logState=%lu status=%s\n",
      entries ? "PASS" : "FAIL", (unsigned long)chk.logCount,
      (unsigned long)chk.logStateCount, statusName(chk.status));
    return entries ? 0 : 1;
}

// ------------------------------------- test F: MSAA resolve fused into the pass that drew it
//
// engine-patches/0542 (DM_NVN_MS_FUSE) changes how nvn_mtl.m encodes nvnCommandBufferDownsample. Today the
// drawing pass stores the 4x samples (Store) and copy_t2t_enc resolves them in a pass of its own (Load +
// StoreAndMultisampleResolve, no draw). With the fusion the drawing pass resolves on its own store. The engine
// opens its colour attachments with storeAction Unknown and decides at the pass end (sd_finish ->
// setColorStoreAction:atIndex:), so what 0542 really encodes is: resolveTexture on the descriptor at creation,
// storeAction Unknown, then setColorStoreAction:StoreAndMultisampleResolve after the draws. When the fusion is
// called off at the end (the slot would have been DontCare, or the pass ends before the resolve op), the same
// descriptor ends with Store and the resolve runs in its own pass afterwards, as today.
//
//   mode 0  separate   the engine today: P Clear + draws + Store; R Load + StoreAndMultisampleResolve, no draw
//   mode 1  fused      P Clear + draws, StoreAndMultisampleResolve + resolveTexture set at creation
//   mode 2  deferred   P resolveTexture + storeAction Unknown, setColorStoreAction:StoreAndMultisampleResolve at the end
//   mode 3  cancelled  P resolveTexture + storeAction Unknown, setColorStoreAction:Store at the end (D must keep its
//                      sentinel), then R as in mode 0
// Each mode runs against the same scene; the resolved textures must be byte-identical. F4 is the same with Metal 4
// encoders (MTL4CommandQueue / MTL4RenderPassDescriptor / argument tables / residency set), which is what the
// engine encodes with. F_srgb / F_srgb_mix measure the sRGB / linear pair case 0542 refuses.

typedef struct { MTLPixelFormat base, attView, resView; } FFormats;   // S's and D's format; S attached through; D resolved through
typedef struct { BOOL ok; int ncb; CBCheck cb[2]; NSData *d, *mid; } FResult;

static id<MTLTexture> fTex(MTLPixelFormat f, NSUInteger samples, MTLTextureUsage u) {
    MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:W height:H mipmapped:NO];
    d.textureType = samples > 1 ? MTLTextureType2DMultisample : MTLTextureType2D;
    d.sampleCount = samples;
    d.mipmapLevelCount = 1;
    d.usage = u;
    d.storageMode = MTLStorageModePrivate;
    return [gDev newTextureWithDescriptor:d];
}

// Clip-space triangles at arbitrary angles with a depth each (Less + write): overlapping, partly hidden, and with
// edges through pixel interiors, so the resolve averages unequal samples. Deterministic (an LCG), no float input.
enum { F_MAXTRI = 64 };
static int fScene(int scene, float tri[][3][4], float col[][4]) {
    int count = scene == 0 ? 6 : scene == 1 ? 24 : 48;
    uint32_t s = 0x9e3779b9u * (uint32_t)(scene + 1);
#define F_RND() (s = s * 1664525u + 1013904223u, (float)((s >> 8) & 0xffffu) / 65535.0f)
    for (int i = 0; i < count; i++) {
        float cx = F_RND() * 1.6f - 0.8f, cy = F_RND() * 1.6f - 0.8f, r = scene == 2 ? 0.15f + F_RND() * 0.9f : 0.2f + F_RND() * 0.7f;
        float a0 = F_RND() * 6.2831853f, z = 0.05f + 0.9f * F_RND();
        for (int v = 0; v < 3; v++) {
            float a = a0 + (float)v * (scene == 2 ? 0.35f : 2.0943951f) + (scene == 2 && v == 2 ? 2.8f : 0.0f);
            tri[i][v][0] = cx + r * cosf(a); tri[i][v][1] = cy + r * sinf(a); tri[i][v][2] = z; tri[i][v][3] = 1.0f;
        }
        col[i][0] = F_RND(); col[i][1] = F_RND(); col[i][2] = F_RND(); col[i][3] = 1.0f;
    }
#undef F_RND
    return count;
}

static id<MTLRenderPipelineState> fPSO(MTLPixelFormat cf) {
    id<MTLLibrary> lib = loadLib(@"quad_classic.metallib");
    if (!lib) return nil;
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [lib newFunctionWithName:@"vs_tri"];
    pd.fragmentFunction = [lib newFunctionWithName:@"fs_solid"];
    pd.colorAttachments[0].pixelFormat = cf;
    pd.rasterSampleCount = 4;
    pd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
    NSError *e = nil;
    id<MTLRenderPipelineState> p = [gDev newRenderPipelineStateWithDescriptor:pd error:&e];
    if (!p) P("  pipeline failed: %s\n", e.localizedDescription.UTF8String);
    return p;
}

static id<MTLDepthStencilState> fDSS(void) {
    MTLDepthStencilDescriptor *dsd = [MTLDepthStencilDescriptor new];
    dsd.depthCompareFunction = MTLCompareFunctionLess;
    dsd.depthWriteEnabled = YES;
    return [gDev newDepthStencilStateWithDescriptor:dsd];
}

static const char *kFMode[4] = {"separate (Store, then Load + StoreAndMultisampleResolve)", "fused at creation (StoreAndMultisampleResolve)",
                                "fused, deferred (Unknown -> setColorStoreAction:StoreAndMultisampleResolve)", "cancelled (Unknown -> Store), then separate"};
static const MTLClearColor kFSentinel = {1.0, 0.0, 1.0, 1.0};   // magenta: no scene colour is exactly (255, 0, 255, 255)

// ---- the legacy encoder (MTLRenderCommandEncoder) form
static FResult fRun(int scene, int mode, FFormats f) {
    FResult r = {0};
    MTLTextureUsage vu = (f.attView != f.base || f.resView != f.base) ? MTLTextureUsagePixelFormatView : 0;
    id<MTLTexture> s = fTex(f.base, 4, MTLTextureUsageRenderTarget | vu);
    id<MTLTexture> ds = fTex(MTLPixelFormatDepth32Float, 4, MTLTextureUsageRenderTarget);
    id<MTLTexture> d = fTex(f.base, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead | vu);
    if (!s || !ds || !d) { P("  texture creation failed\n"); return r; }
    id<MTLTexture> sa = f.attView == f.base ? s : [s newTextureViewWithPixelFormat:f.attView];
    id<MTLTexture> dr = f.resView == f.base ? d : [d newTextureViewWithPixelFormat:f.resView];
    id<MTLRenderPipelineState> pso = fPSO(f.attView);
    if (!sa || !dr || !pso) return r;
    r.ok = YES;

    id<MTLCommandBuffer> cb = newCB();
    // D's sentinel, in a pass of its own
    MTLRenderPassDescriptor *cp = [MTLRenderPassDescriptor renderPassDescriptor];
    cp.colorAttachments[0].texture = d; cp.colorAttachments[0].loadAction = MTLLoadActionClear;
    cp.colorAttachments[0].clearColor = kFSentinel; cp.colorAttachments[0].storeAction = MTLStoreActionStore;
    [[cb renderCommandEncoderWithDescriptor:cp] endEncoding];

    // P: the pass that draws the samples
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    MTLRenderPassColorAttachmentDescriptor *c = rp.colorAttachments[0];
    c.texture = sa; c.loadAction = MTLLoadActionClear; c.clearColor = MTLClearColorMake(0, 0, 0, 1);
    if (mode == 0) c.storeAction = MTLStoreActionStore;
    else { c.resolveTexture = dr; c.storeAction = mode == 1 ? MTLStoreActionStoreAndMultisampleResolve : MTLStoreActionUnknown; }
    rp.depthAttachment.texture = ds; rp.depthAttachment.loadAction = MTLLoadActionClear; rp.depthAttachment.clearDepth = 1.0;
    rp.depthAttachment.storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pso]; [enc setDepthStencilState:fDSS()]; [enc setCullMode:MTLCullModeNone];
    float tri[F_MAXTRI][3][4], col[F_MAXTRI][4]; int n = fScene(scene, tri, col);
    for (int i = 0; i < n; i++) {
        [enc setVertexBytes:tri[i] length:sizeof tri[i] atIndex:0];
        [enc setFragmentBytes:col[i] length:sizeof col[i] atIndex:1];
        [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    if (mode == 2) [enc setColorStoreAction:MTLStoreActionStoreAndMultisampleResolve atIndex:0];
    if (mode == 3) [enc setColorStoreAction:MTLStoreActionStore atIndex:0];
    [enc endEncoding];

    if (mode == 3) { r.cb[r.ncb++] = inspect(cb); r.mid = readback(d); cb = newCB(); }
    if (mode == 0 || mode == 3) {   // R: copy_t2t_enc's pass of its own (base textures, as tex_mtl_all gives them)
        MTLRenderPassDescriptor *rr = [MTLRenderPassDescriptor renderPassDescriptor];
        rr.colorAttachments[0].texture = s; rr.colorAttachments[0].resolveTexture = d;
        rr.colorAttachments[0].loadAction = MTLLoadActionLoad; rr.colorAttachments[0].storeAction = MTLStoreActionStoreAndMultisampleResolve;
        [[cb renderCommandEncoderWithDescriptor:rr] endEncoding];
    }
    r.cb[r.ncb++] = inspect(cb);
    r.d = readback(d);
    return r;
}

// ---- the Metal 4 form, as nvn_mtl.m encodes: MTL4 command buffers from an allocator, argument tables, a residency
// set, a consumer barrier at the start of every encoder after the first (m4: enc_r_begin_pass / enc_r_begin)
static id<MTL4CommandQueue> gQ4 API_AVAILABLE(macos(26.0));
static BOOL initMetal4(void) {
    if (@available(macOS 26.0, *)) { gQ4 = [gDev newMTL4CommandQueue]; if (gQ4) return YES; }
    P("  (no MTL4CommandQueue on this device / OS)\n");
    return NO;
}
static id<MTL4CommandBuffer> newCB4(void) API_AVAILABLE(macos(26.0)) {
    id<MTL4CommandAllocator> al = [gDev newCommandAllocator];
    id<MTL4CommandBuffer> cb = [gDev newCommandBuffer];
    MTL4CommandBufferOptions *o = [MTL4CommandBufferOptions new];
    if (gLogState) o.logState = gLogState;
    [cb beginCommandBufferWithAllocator:al options:o];
    return cb;
}
// Commit and wait for the commit feedback. A Metal 4 command buffer has no -logs and no status: the feedback's error
// is the execution status, and shader validation reports through the log state (logStateCount).
static CBCheck inspect4(id<MTL4CommandBuffer> cb, id<MTLResidencySet> rs) API_AVAILABLE(macos(26.0)) {
    CBCheck r = {0};
    [gLogMessages removeAllObjects];
    [cb useResidencySet:rs];
    [cb endCommandBuffer];
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    __block NSError *err = nil;
    MTL4CommitOptions *o = [MTL4CommitOptions new];
    [o addFeedbackHandler:^(id<MTL4CommitFeedback> fb) { err = fb.error; dispatch_semaphore_signal(sem); }];
    id<MTL4CommandBuffer> a[1] = {cb};
    [gQ4 commit:a count:1 options:o];
    dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
    r.status = err ? MTLCommandBufferStatusError : MTLCommandBufferStatusCompleted;
    r.error = err;
    r.logStateCount = gLogMessages.count;
    P("  [MTL4] commit feedback: %s%s%s   logState messages=%lu\n", err ? "error " : "no error", err ? err.localizedDescription.UTF8String : "", "",
      (unsigned long)gLogMessages.count);
    return r;
}
static FResult fRun4(int scene, int mode, FFormats f) API_AVAILABLE(macos(26.0)) {
    FResult r = {0};
    id<MTLTexture> s = fTex(f.base, 4, MTLTextureUsageRenderTarget);
    id<MTLTexture> ds = fTex(MTLPixelFormatDepth32Float, 4, MTLTextureUsageRenderTarget);
    id<MTLTexture> d = fTex(f.base, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead);
    id<MTLRenderPipelineState> pso = fPSO(f.base);
    if (!s || !ds || !d || !pso) { P("  creation failed\n"); return r; }
    float tri[F_MAXTRI][3][4], col[F_MAXTRI][4]; int n = fScene(scene, tri, col);
    // every draw's parameters in one buffer, addressed through the argument tables (encode_args' form)
    id<MTLBuffer> args = [gDev newBufferWithLength:(NSUInteger)n * 64 options:MTLResourceStorageModeShared];
    for (int i = 0; i < n; i++) { memcpy((uint8_t *)args.contents + i * 64, tri[i], 48); memcpy((uint8_t *)args.contents + i * 64 + 48, col[i], 16); }
    MTL4ArgumentTableDescriptor *ad = [MTL4ArgumentTableDescriptor new]; ad.maxBufferBindCount = 2;
    NSError *e = nil;
    id<MTL4ArgumentTable> vt = [gDev newArgumentTableWithDescriptor:ad error:&e], ft = [gDev newArgumentTableWithDescriptor:ad error:&e];
    MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new]; rd.initialCapacity = 8;
    id<MTLResidencySet> rs = [gDev newResidencySetWithDescriptor:rd error:&e];
    if (!vt || !ft || !rs || !args) { P("  MTL4 setup failed: %s\n", e.localizedDescription.UTF8String); return r; }
    [rs addAllocation:s]; [rs addAllocation:ds]; [rs addAllocation:d]; [rs addAllocation:args]; [rs commit];
    r.ok = YES;

    id<MTL4CommandBuffer> cb = newCB4();
    MTL4RenderPassDescriptor *cp = [MTL4RenderPassDescriptor new];
    cp.colorAttachments[0].texture = d; cp.colorAttachments[0].loadAction = MTLLoadActionClear;
    cp.colorAttachments[0].clearColor = kFSentinel; cp.colorAttachments[0].storeAction = MTLStoreActionStore;
    [[cb renderCommandEncoderWithDescriptor:cp] endEncoding];

    MTL4RenderPassDescriptor *rp = [MTL4RenderPassDescriptor new];
    MTLRenderPassColorAttachmentDescriptor *c = rp.colorAttachments[0];
    c.texture = s; c.loadAction = MTLLoadActionClear; c.clearColor = MTLClearColorMake(0, 0, 0, 1);
    if (mode == 0) c.storeAction = MTLStoreActionStore;
    else { c.resolveTexture = d; c.storeAction = mode == 1 ? MTLStoreActionStoreAndMultisampleResolve : MTLStoreActionUnknown; }
    rp.depthAttachment.texture = ds; rp.depthAttachment.loadAction = MTLLoadActionClear; rp.depthAttachment.clearDepth = 1.0;
    rp.depthAttachment.storeAction = MTLStoreActionStore;
    id<MTL4RenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
    [enc setRenderPipelineState:pso]; [enc setDepthStencilState:fDSS()]; [enc setCullMode:MTLCullModeNone];
    [enc setArgumentTable:vt atStages:MTLRenderStageVertex]; [enc setArgumentTable:ft atStages:MTLRenderStageFragment];
    for (int i = 0; i < n; i++) {
        [vt setAddress:args.gpuAddress + (uint64_t)i * 64 atIndex:0];
        [ft setAddress:args.gpuAddress + (uint64_t)i * 64 + 48 atIndex:1];
        [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    if (mode == 2) [enc setColorStoreAction:MTLStoreActionStoreAndMultisampleResolve atIndex:0];
    if (mode == 3) [enc setColorStoreAction:MTLStoreActionStore atIndex:0];
    [enc barrierAfterStages:MTLStageAll beforeQueueStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
    [enc endEncoding];

    if (mode == 3) { r.cb[r.ncb++] = inspect4(cb, rs); r.mid = readback(d); cb = newCB4(); }
    if (mode == 0 || mode == 3) {
        MTL4RenderPassDescriptor *rr = [MTL4RenderPassDescriptor new];
        rr.colorAttachments[0].texture = s; rr.colorAttachments[0].resolveTexture = d;
        rr.colorAttachments[0].loadAction = MTLLoadActionLoad; rr.colorAttachments[0].storeAction = MTLStoreActionStoreAndMultisampleResolve;
        id<MTL4RenderCommandEncoder> re = [cb renderCommandEncoderWithDescriptor:rr];
        [re barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
        [re endEncoding];
    }
    r.cb[r.ncb++] = inspect4(cb, rs);
    r.d = readback(d);
    return r;
}

static int fClean(const FResult *r) {
    for (int i = 0; i < r->ncb; i++)
        if (r->cb[i].logCount || r->cb[i].logStateCount || r->cb[i].error || r->cb[i].status != MTLCommandBufferStatusCompleted) return 0;
    return 1;
}
static int fIsSentinel(NSData *px) {
    const uint8_t *p = px.bytes;
    for (NSUInteger i = 0; i < px.length; i += 4) if (p[i] != 255 || p[i + 1] != 0 || p[i + 2] != 255 || p[i + 3] != 255) return 0;
    return 1;
}
// tests f / f4: modes 0..2 on three scenes; f_cancel / f4_cancel: mode 3
static int testF(int mtl4, int cancel) {
    if (mtl4 && !initMetal4()) { P("RESULT|F4|NOT_EXECUTABLE|no Metal 4 queue\n"); return 1; }
    FFormats f = {MTLPixelFormatRGBA8Unorm, MTLPixelFormatRGBA8Unorm, MTLPixelFormatRGBA8Unorm};
    const char *tag = mtl4 ? "F4" : "F";
    P("\n== TEST %s%s: 4x MSAA RGBA8Unorm %dx%d, resolve in a pass of its own vs in the pass that drew it (%s encoders) ==\n", tag, cancel ? "_cancel" : "", W, H,
      mtl4 ? "Metal 4" : "MTLRenderCommandEncoder");
    int failures = 0;
    for (int scene = cancel ? 2 : 0; scene < 3; scene++) {
        float tri[F_MAXTRI][3][4], col[F_MAXTRI][4];
        P("  --- scene %d (%d triangles) ---\n", scene, fScene(scene, tri, col));
        FResult rr[4]; int modes[3] = {0, cancel ? 3 : 1, cancel ? 3 : 2}, nm = cancel ? 2 : 3;
        for (int k = 0; k < nm; k++) {
            P("  [mode %d: %s]\n", modes[k], kFMode[modes[k]]);
            if (mtl4) { if (@available(macOS 26.0, *)) rr[k] = fRun4(scene, modes[k], f); } else rr[k] = fRun(scene, modes[k], f);
            if (!rr[k].ok) { P("RESULT|%s_s%d|NOT_EXECUTABLE|creation failed (mode %d)\n", tag, scene, modes[k]); return 1; }
            describePixelRun(modes[k] == 0 ? "separate" : modes[k] == 3 ? "cancelled" : "fused", rr[k].d.bytes);
        }
        int bad = 0, diff = 0;
        for (int k = 0; k < nm; k++) bad |= !fClean(&rr[k]);
        for (int k = 1; k < nm; k++) { P("  mode %d vs mode 0:", modes[k]); int dk = compareBytes(rr[0].d, rr[k].d); diff |= dk != 0; }
        if (cancel) {
            int kept = fIsSentinel(rr[1].mid);
            P("  after the cancelled pass, before its resolve pass: D %s\n", kept ? "still holds its sentinel everywhere (no resolve happened)" : "CHANGED (a resolve happened anyway)");
            bad |= !kept;
        }
        // the scene must exercise the resolve: without MSAA the picture holds at most one colour per triangle plus the
        // background; every colour beyond that is an edge pixel whose samples the resolve averaged
        NSUInteger dc = distinctColors(rr[0].d.bytes), flat = (NSUInteger)fScene(scene, tri, col) + 1;
        P("  distinct colours %lu, of which at least %lu are averaged edge pixels\n", (unsigned long)dc, (unsigned long)(dc > flat ? dc - flat : 0));
        if (dc < flat + 16) { P("  WARNING: only %lu distinct colours, the scene may not exercise MSAA\n", (unsigned long)dc); bad = 1; }
        bad |= diff;
        P("  RESULT: %s\n", bad ? "FAIL" : "PASS (byte-identical resolved textures, no error, no log entry)");
        P("RESULT|%s%s_s%d|%s|diff=%d colours=%lu logs=%lu logState=%lu\n", tag, cancel ? "_cancel" : "", scene, bad ? "FAIL" : "PASS", diff, (unsigned long)dc,
          (unsigned long)(rr[0].cb[0].logCount + rr[1].cb[0].logCount + (nm > 2 ? rr[2].cb[0].logCount : 0)),
          (unsigned long)(rr[0].cb[0].logStateCount + rr[1].cb[0].logStateCount + (nm > 2 ? rr[2].cb[0].logStateCount : 0)));
        failures += bad;
    }
    return failures ? 1 : 0;
}

// f_srgb: the engine draws a linear texture through an sRGB view (attach: newTextureViewWithPixelFormat) and today
// resolves the BASE textures (copy_t2t_enc: tex_mtl_all, format must be equal): the resolve averages the stored sRGB
// bytes. Fused, the attachment is the view, so the resolve target must be D's sRGB view: does that average the same?
// f_srgb_mix: the same view attachment resolved straight into the linear D (formats differ): accepted at all?
static int testFsrgb(int mix) {
    FFormats sep = {MTLPixelFormatRGBA8Unorm, MTLPixelFormatRGBA8Unorm_sRGB, MTLPixelFormatRGBA8Unorm};
    FFormats fus = {MTLPixelFormatRGBA8Unorm, MTLPixelFormatRGBA8Unorm_sRGB, mix ? MTLPixelFormatRGBA8Unorm : MTLPixelFormatRGBA8Unorm_sRGB};
    const char *id_ = mix ? "F_srgb_mix" : "F_srgb";
    P("\n== TEST %s: RGBA8Unorm drawn through an RGBA8Unorm_sRGB view, resolved %s ==\n", id_,
      mix ? "in the pass into the LINEAR destination (formats differ)" : "in the pass into an sRGB view of the destination");
    P("  [separate, the engine today: base RGBA8Unorm -> base RGBA8Unorm]\n");
    FResult a = fRun(2, 0, sep);
    P("  [fused, deferred]\n");
    FResult b = fRun(2, 2, fus);
    if (!a.ok || !b.ok) { P("RESULT|%s|NOT_EXECUTABLE|creation failed\n", id_); return 1; }
    describePixelRun("separate", a.d.bytes); describePixelRun("fused", b.d.bytes);
    int d = compareBytes(a.d, b.d);
    // how far apart, per channel byte
    const uint8_t *pa = a.d.bytes, *pb = b.d.bytes; int maxd = 0; NSUInteger nd = 0;
    for (NSUInteger i = 0; i < a.d.length; i++) { int x = abs((int)pa[i] - (int)pb[i]); if (x) nd++; if (x > maxd) maxd = x; }
    P("  differing bytes %lu of %lu, largest difference %d\n", (unsigned long)nd, (unsigned long)a.d.length, maxd);
    int clean = fClean(&a) && fClean(&b);
    P("RESULT|%s|%s|diff=%d bytes=%lu max=%d clean=%d\n", id_, d == 0 && clean ? "EQUAL" : clean ? "DIFFERENT" : "ERROR", d, (unsigned long)nd, maxd, clean);
    return 0;   // a measurement, not a pass/fail: 0542 refuses this case either way
}

// f_mrt / f4_mrt: two 4x colour attachments drawn by the same draws (each fragment writes both), resolved as the engine does today for two
// Downsamples (Store both, then two passes of their own, Load + StoreAndMultisampleResolve each) vs both resolved by the store of the drawing
// pass in the deferred form 0542 encodes for a run of resolves (resolveTexture on both slots at creation, Unknown, then
// setColorStoreAction:StoreAndMultisampleResolve on both after the draws): both destinations byte-identical, no error, no log?
static id<MTLRenderPipelineState> fPSO2(void) {
    id<MTLLibrary> lib = loadLib(@"quad_classic.metallib");
    if (!lib) return nil;
    MTLRenderPipelineDescriptor *pd = [MTLRenderPipelineDescriptor new];
    pd.vertexFunction = [lib newFunctionWithName:@"vs_tri"];
    pd.fragmentFunction = [lib newFunctionWithName:@"fs_solid2"];
    pd.colorAttachments[0].pixelFormat = pd.colorAttachments[1].pixelFormat = MTLPixelFormatRGBA8Unorm;
    pd.rasterSampleCount = 4;
    pd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
    NSError *e = nil;
    id<MTLRenderPipelineState> p = [gDev newRenderPipelineStateWithDescriptor:pd error:&e];
    if (!p) P("  pipeline failed: %s\n", e.localizedDescription.UTF8String);
    return p;
}
typedef struct { BOOL ok; int ncb; CBCheck cb[2]; NSData *d[2]; } FMResult;
static FMResult fRunMRT(int scene, int fused) {
    FMResult r = {0};
    id<MTLTexture> s[2] = {fTex(MTLPixelFormatRGBA8Unorm, 4, MTLTextureUsageRenderTarget), fTex(MTLPixelFormatRGBA8Unorm, 4, MTLTextureUsageRenderTarget)};
    id<MTLTexture> d[2] = {fTex(MTLPixelFormatRGBA8Unorm, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead), fTex(MTLPixelFormatRGBA8Unorm, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead)};
    id<MTLTexture> ds = fTex(MTLPixelFormatDepth32Float, 4, MTLTextureUsageRenderTarget);
    id<MTLRenderPipelineState> pso = fPSO2();
    if (!s[0] || !s[1] || !d[0] || !d[1] || !ds || !pso) { P("  creation failed\n"); return r; }
    r.ok = YES;
    id<MTLCommandBuffer> cb = newCB();
    for (int k = 0; k < 2; k++) {   // the destinations' sentinel, in passes of their own
        MTLRenderPassDescriptor *cp = [MTLRenderPassDescriptor renderPassDescriptor];
        cp.colorAttachments[0].texture = d[k]; cp.colorAttachments[0].loadAction = MTLLoadActionClear;
        cp.colorAttachments[0].clearColor = kFSentinel; cp.colorAttachments[0].storeAction = MTLStoreActionStore;
        [[cb renderCommandEncoderWithDescriptor:cp] endEncoding];
    }
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    for (int k = 0; k < 2; k++) {
        MTLRenderPassColorAttachmentDescriptor *c = rp.colorAttachments[k];
        c.texture = s[k]; c.loadAction = MTLLoadActionClear; c.clearColor = MTLClearColorMake(0, 0, 0, 1);
        if (fused) { c.resolveTexture = d[k]; c.storeAction = MTLStoreActionUnknown; } else c.storeAction = MTLStoreActionStore;
    }
    rp.depthAttachment.texture = ds; rp.depthAttachment.loadAction = MTLLoadActionClear; rp.depthAttachment.clearDepth = 1.0;
    rp.depthAttachment.storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pso]; [enc setDepthStencilState:fDSS()]; [enc setCullMode:MTLCullModeNone];
    float tri[F_MAXTRI][3][4], col[F_MAXTRI][4]; int n = fScene(scene, tri, col);
    for (int i = 0; i < n; i++) {
        [enc setVertexBytes:tri[i] length:sizeof tri[i] atIndex:0];
        [enc setFragmentBytes:col[i] length:sizeof col[i] atIndex:1];
        [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    if (fused) for (int k = 0; k < 2; k++) [enc setColorStoreAction:MTLStoreActionStoreAndMultisampleResolve atIndex:(NSUInteger)k];
    [enc endEncoding];
    if (!fused) for (int k = 0; k < 2; k++) {   // copy_t2t_enc's pass of its own, once per Downsample
        MTLRenderPassDescriptor *rr = [MTLRenderPassDescriptor renderPassDescriptor];
        rr.colorAttachments[0].texture = s[k]; rr.colorAttachments[0].resolveTexture = d[k];
        rr.colorAttachments[0].loadAction = MTLLoadActionLoad; rr.colorAttachments[0].storeAction = MTLStoreActionStoreAndMultisampleResolve;
        [[cb renderCommandEncoderWithDescriptor:rr] endEncoding];
    }
    r.cb[r.ncb++] = inspect(cb);
    r.d[0] = readback(d[0]); r.d[1] = readback(d[1]);
    return r;
}
static FMResult fRunMRT4(int scene, int fused) API_AVAILABLE(macos(26.0)) {
    FMResult r = {0};
    id<MTLTexture> s[2] = {fTex(MTLPixelFormatRGBA8Unorm, 4, MTLTextureUsageRenderTarget), fTex(MTLPixelFormatRGBA8Unorm, 4, MTLTextureUsageRenderTarget)};
    id<MTLTexture> d[2] = {fTex(MTLPixelFormatRGBA8Unorm, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead), fTex(MTLPixelFormatRGBA8Unorm, 1, MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead)};
    id<MTLTexture> ds = fTex(MTLPixelFormatDepth32Float, 4, MTLTextureUsageRenderTarget);
    id<MTLRenderPipelineState> pso = fPSO2();
    if (!s[0] || !s[1] || !d[0] || !d[1] || !ds || !pso) { P("  creation failed\n"); return r; }
    float tri[F_MAXTRI][3][4], col[F_MAXTRI][4]; int n = fScene(scene, tri, col);
    id<MTLBuffer> args = [gDev newBufferWithLength:(NSUInteger)n * 64 options:MTLResourceStorageModeShared];
    for (int i = 0; i < n; i++) { memcpy((uint8_t *)args.contents + i * 64, tri[i], 48); memcpy((uint8_t *)args.contents + i * 64 + 48, col[i], 16); }
    MTL4ArgumentTableDescriptor *ad = [MTL4ArgumentTableDescriptor new]; ad.maxBufferBindCount = 2;
    NSError *e = nil;
    id<MTL4ArgumentTable> vt = [gDev newArgumentTableWithDescriptor:ad error:&e], ft = [gDev newArgumentTableWithDescriptor:ad error:&e];
    MTLResidencySetDescriptor *rd = [MTLResidencySetDescriptor new]; rd.initialCapacity = 8;
    id<MTLResidencySet> rs = [gDev newResidencySetWithDescriptor:rd error:&e];
    if (!vt || !ft || !rs || !args) { P("  MTL4 setup failed: %s\n", e.localizedDescription.UTF8String); return r; }
    for (int k = 0; k < 2; k++) { [rs addAllocation:s[k]]; [rs addAllocation:d[k]]; }
    [rs addAllocation:ds]; [rs addAllocation:args]; [rs commit];
    r.ok = YES;
    id<MTL4CommandBuffer> cb = newCB4();
    for (int k = 0; k < 2; k++) {
        MTL4RenderPassDescriptor *cp = [MTL4RenderPassDescriptor new];
        cp.colorAttachments[0].texture = d[k]; cp.colorAttachments[0].loadAction = MTLLoadActionClear;
        cp.colorAttachments[0].clearColor = kFSentinel; cp.colorAttachments[0].storeAction = MTLStoreActionStore;
        id<MTL4RenderCommandEncoder> ce = [cb renderCommandEncoderWithDescriptor:cp];
        [ce barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
        [ce endEncoding];
    }
    MTL4RenderPassDescriptor *rp = [MTL4RenderPassDescriptor new];
    for (int k = 0; k < 2; k++) {
        MTLRenderPassColorAttachmentDescriptor *c = rp.colorAttachments[k];
        c.texture = s[k]; c.loadAction = MTLLoadActionClear; c.clearColor = MTLClearColorMake(0, 0, 0, 1);
        if (fused) { c.resolveTexture = d[k]; c.storeAction = MTLStoreActionUnknown; } else c.storeAction = MTLStoreActionStore;
    }
    rp.depthAttachment.texture = ds; rp.depthAttachment.loadAction = MTLLoadActionClear; rp.depthAttachment.clearDepth = 1.0;
    rp.depthAttachment.storeAction = MTLStoreActionStore;
    id<MTL4RenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
    [enc setRenderPipelineState:pso]; [enc setDepthStencilState:fDSS()]; [enc setCullMode:MTLCullModeNone];
    [enc setArgumentTable:vt atStages:MTLRenderStageVertex]; [enc setArgumentTable:ft atStages:MTLRenderStageFragment];
    for (int i = 0; i < n; i++) {
        [vt setAddress:args.gpuAddress + (uint64_t)i * 64 atIndex:0];
        [ft setAddress:args.gpuAddress + (uint64_t)i * 64 + 48 atIndex:1];
        [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    }
    if (fused) for (int k = 0; k < 2; k++) [enc setColorStoreAction:MTLStoreActionStoreAndMultisampleResolve atIndex:(NSUInteger)k];
    [enc barrierAfterStages:MTLStageAll beforeQueueStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
    [enc endEncoding];
    if (!fused) for (int k = 0; k < 2; k++) {
        MTL4RenderPassDescriptor *rr = [MTL4RenderPassDescriptor new];
        rr.colorAttachments[0].texture = s[k]; rr.colorAttachments[0].resolveTexture = d[k];
        rr.colorAttachments[0].loadAction = MTLLoadActionLoad; rr.colorAttachments[0].storeAction = MTLStoreActionStoreAndMultisampleResolve;
        id<MTL4RenderCommandEncoder> re = [cb renderCommandEncoderWithDescriptor:rr];
        [re barrierAfterQueueStages:MTLStageAll beforeStages:MTLStageAll visibilityOptions:MTL4VisibilityOptionDevice];
        [re endEncoding];
    }
    r.cb[r.ncb++] = inspect4(cb, rs);
    r.d[0] = readback(d[0]); r.d[1] = readback(d[1]);
    return r;
}
static int testFmrt(int mtl4) {
    if (mtl4 && !initMetal4()) { P("RESULT|F4_mrt|NOT_EXECUTABLE|no Metal 4 queue\n"); return 1; }
    const char *tag = mtl4 ? "F4_mrt" : "F_mrt";
    P("\n== TEST %s: two 4x MSAA RGBA8Unorm %dx%d attachments, two resolve passes of their own vs both resolved by the drawing pass's deferred store (%s encoders) ==\n",
      tag, W, H, mtl4 ? "Metal 4" : "MTLRenderCommandEncoder");
    int failures = 0;
    for (int scene = 1; scene < 3; scene++) {
        FMResult a = {0}, b = {0};
        if (mtl4) { if (@available(macOS 26.0, *)) { a = fRunMRT4(scene, 0); b = fRunMRT4(scene, 1); } } else { a = fRunMRT(scene, 0); b = fRunMRT(scene, 1); }
        if (!a.ok || !b.ok) { P("RESULT|%s_s%d|NOT_EXECUTABLE|creation failed\n", tag, scene); return 1; }
        int diff = 0, clean = 1;
        for (int k = 0; k < 2; k++) {
            char l[48]; snprintf(l, sizeof l, "separate d%d", k); describePixelRun(l, a.d[k].bytes); snprintf(l, sizeof l, "fused d%d", k); describePixelRun(l, b.d[k].bytes);
            P("  d%d fused vs separate:", k); diff |= compareBytes(a.d[k], b.d[k]) != 0;
        }
        for (int i = 0; i < a.ncb; i++) clean &= !a.cb[i].logCount && !a.cb[i].logStateCount && !a.cb[i].error && a.cb[i].status == MTLCommandBufferStatusCompleted;
        for (int i = 0; i < b.ncb; i++) clean &= !b.cb[i].logCount && !b.cb[i].logStateCount && !b.cb[i].error && b.cb[i].status == MTLCommandBufferStatusCompleted;
        int same01 = [a.d[0] isEqualToData:a.d[1]];
        NSUInteger c0 = distinctColors(a.d[0].bytes), c1 = distinctColors(a.d[1].bytes);
        int bad = diff || !clean || same01 || fIsSentinel(b.d[0]) || fIsSentinel(b.d[1]);
        P("  distinct colours d0 %lu, d1 %lu; the two destinations %s\n", (unsigned long)c0, (unsigned long)c1, same01 ? "EQUAL (the scene does not tell them apart)" : "differ");
        P("RESULT|%s_s%d|%s|diff=%d colours=%lu/%lu clean=%d\n", tag, scene, bad ? "FAIL" : "PASS", diff, (unsigned long)c0, (unsigned long)c1, clean);
        failures += bad;
    }
    return failures ? 1 : 0;
}

// ---------------------------------------------------------------- G / H: the memoryless promotion (engine-patches/0543, 0544)
#include "memless_g.m"

// ---------------------------------------------------------------- driver

static NSString *selfPath(void) {
    char raw[4096];
    uint32_t size = sizeof(raw);
    if (_NSGetExecutablePath(raw, &size) != 0) return nil;
    char real[4096];
    if (!realpath(raw, real)) return [NSString stringWithUTF8String:raw];
    return [NSString stringWithUTF8String:real];
}

typedef struct { char ident[32]; char outcome[64]; char detail[384]; } Row;
enum { MAX_ROWS = 96 };
static Row gRows[MAX_ROWS];
static int gRowCount;

static void addRow(const char *ident, const char *outcome, const char *detail) {
    Row *r = &gRows[gRowCount % MAX_ROWS];
    snprintf(r->ident, sizeof(r->ident), "%s", ident);
    snprintf(r->outcome, sizeof(r->outcome), "%s", outcome);
    snprintf(r->detail, sizeof(r->detail), "%s", detail ? detail : "");
    gRowCount++;
}

static void parseResults(NSString *text) {
    for (NSString *line in [text componentsSeparatedByString:@"\n"]) {
        if (![line hasPrefix:@"RESULT|"]) continue;
        NSArray *f = [line componentsSeparatedByString:@"|"];
        if (f.count < 3) continue;
        addRow([(NSString *)f[1] UTF8String], [(NSString *)f[2] UTF8String],
               f.count > 3 ? [(NSString *)f[3] UTF8String] : "");
    }
}

// Run one child (this same binary with --test X) and print everything it said.
static int runChild(NSString *test) {
    NSTask *t = [NSTask new];
    t.executableURL = [NSURL fileURLWithPath:selfPath()];
    t.arguments = @[@"--test", test];
    NSPipe *op = [NSPipe pipe], *ep = [NSPipe pipe];
    t.standardOutput = op;
    t.standardError = ep;
    NSError *e = nil;
    if (![t launchAndReturnError:&e]) {
        P("  [driver] cannot launch child: %s\n", e.localizedDescription.UTF8String);
        return 1;
    }
    NSData *od = [op.fileHandleForReading readDataToEndOfFile];
    NSData *ed = [ep.fileHandleForReading readDataToEndOfFile];
    [t waitUntilExit];
    NSString *out = [[NSString alloc] initWithData:od encoding:NSUTF8StringEncoding] ?: @"";
    NSString *err = [[NSString alloc] initWithData:ed encoding:NSUTF8StringEncoding] ?: @"";

    for (NSString *l in [out componentsSeparatedByString:@"\n"])
        if (l.length) P("  | %s\n", l.UTF8String);
    for (NSString *l in [err componentsSeparatedByString:@"\n"])
        if (l.length) P("  ! %s\n", l.UTF8String);

    int code = t.terminationStatus;
    if (t.terminationReason == NSTaskTerminationReasonUncaughtSignal) {
        P("  [driver] child killed by signal %d%s\n", code,
          code == SIGABRT ? " (SIGABRT: MTL_DEBUG_LAYER_ERROR_MODE=assert)" : "");
        // Keep the validation text in the summary: it is the actual finding.
        NSString *detail = @"process died on a validation error";
        NSRange r = [err rangeOfString:@"failed assertion"];
        if (r.location != NSNotFound) {
            NSString *s = [err substringFromIndex:r.location + r.length];
            s = [s stringByReplacingOccurrencesOfString:@"\n" withString:@" "];
            s = [s stringByReplacingOccurrencesOfString:@"`" withString:@""];
            s = [s stringByReplacingOccurrencesOfString:@"  " withString:@" "];
            s = [s stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
            if (s.length > 200) s = [s substringToIndex:200];
            detail = s;
        }
        addRow(test.UTF8String, code == SIGABRT ? "REJECTED(assert)" : "CRASH(signal)", detail.UTF8String);
        return 1;
    }
    parseResults(out);
    return code;
}

static void printSummary(void) {
    P("\n================ SUMMARY ================\n");
    P("%-7s %-20s %s\n", "test", "outcome", "detail");
    P("%-7s %-20s %s\n", "------", "-------------------", "-------------------------------");
    for (int i = 0; i < gRowCount && i < MAX_ROWS; i++)
        P("%-7s %-20s %s\n", gRows[i].ident, gRows[i].outcome, gRows[i].detail);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        setvbuf(stdout, NULL, _IOLBF, 0);

        // Shader dir from the real executable path, so the tool works from any cwd.
        NSString *prog = selfPath() ?: [[NSProcessInfo processInfo] arguments][0];
        gShaderDir = [[prog stringByDeletingLastPathComponent]
                      stringByAppendingPathComponent:@"shaders"];

        NSString *only = nil;
        for (int i = 1; i < argc; i++)
            if (!strcmp(argv[i], "--test") && i + 1 < argc)
                only = [NSString stringWithUTF8String:argv[++i]];

        if (!initMetal()) return 2;

        if (only) {
            if ([only isEqualToString:@"a"]) return testA();
            if ([only isEqualToString:@"a2"]) return testA2();
            if ([only isEqualToString:@"b"]) return testB();
            if ([only isEqualToString:@"d"]) return testD();
            if ([only isEqualToString:@"f"]) return testF(0, 0);
            if ([only isEqualToString:@"f_cancel"]) return testF(0, 1);
            if ([only isEqualToString:@"f4"]) return testF(1, 0);
            if ([only isEqualToString:@"f4_cancel"]) return testF(1, 1);
            if ([only isEqualToString:@"f_srgb"]) return testFsrgb(0);
            if ([only isEqualToString:@"f_srgb_mix"]) return testFsrgb(1);
            if ([only isEqualToString:@"f_mrt"]) return testFmrt(0);
            if ([only isEqualToString:@"f4_mrt"]) return testFmrt(1);
            if ([only isEqualToString:@"G_d32"]) return testG(0, NO);
            if ([only isEqualToString:@"G_ds"]) return testG(1, NO);
            if ([only isEqualToString:@"G_ms"]) return testG(2, NO);
            if ([only isEqualToString:@"G_d32_res"]) return testG(0, YES);
            if ([only isEqualToString:@"G_usage"]) return testGusage();
            if ([only isEqualToString:@"H_tex"]) return testH(0);
            if ([only isEqualToString:@"H_heap"]) return testH(1);
            if ([only isEqualToString:@"H_read"]) return testHread();
            if ([only isEqualToString:@"H_free"]) return testHfree(0);
            if ([only isEqualToString:@"H_memless"]) return testHmemless();
            if ([only isEqualToString:@"H_free_heap"]) return testHfree(1);
            if ([only hasPrefix:@"C_f"]) return runBlitReadCase([only isEqualToString:@"C_f"]);
            if ([only hasPrefix:@"C_"]) return runCase(only.UTF8String);
            P("unknown test %s\n", only.UTF8String);
            return 2;
        }

        P("================================================================\n");
        P(" metal-oracle — Metal 3 accelerator rules, checked on this Mac\n");
        P(" no iPhone involved; everything below is real GPU execution\n");
        P("================================================================\n");
        P("\n== ENV ==\n");
        const char *e1 = getenv("MTL_DEBUG_LAYER");
        const char *e2 = getenv("MTL_DEBUG_LAYER_ERROR_MODE");
        const char *e3 = getenv("MTL_SHADER_VALIDATION");
        P("  MTL_DEBUG_LAYER            = %s\n", e1 ? e1 : "(unset)");
        P("  MTL_DEBUG_LAYER_ERROR_MODE = %s\n", e2 ? e2 : "(unset)");
        P("  MTL_SHADER_VALIDATION      = %s\n", e3 ? e3 : "(unset)");
        P("  os                         = %s\n",
          [[[NSProcessInfo processInfo] operatingSystemVersionString] UTF8String]);
        printDeviceFacts();

        int rc = 0;
        rc |= runChild(@"a");
        rc |= runChild(@"a2");
        rc |= runChild(@"b");

        P("\n---- TEST C: forbidden configurations (one child process each) ----\n");
        for (size_t i = 0; i < sizeof(kCases) / sizeof(kCases[0]); i++)
            runChild([NSString stringWithUTF8String:kCases[i].ident]);
        runChild(@"C_f");    // blit read-back of a memoryless texture
        runChild(@"C_f2");   // control: same blit from a private texture

        rc |= runChild(@"d");

        P("\n---- TEST F: MSAA resolve fused into the drawing pass (engine-patches/0542) ----\n");
        rc |= runChild(@"f");
        rc |= runChild(@"f4");
        rc |= runChild(@"f_mrt");    // two attachments, two resolves: both at the drawing pass's store (0542's run of resolves)
        rc |= runChild(@"f4_mrt");
        // measurements, like test C: with the validation layer the cancelled form is refused (the finding), without it the
        // resolve simply does not happen; 0542 refuses the sRGB / linear pair whatever F_srgb / F_srgb_mix say
        runChild(@"f_cancel");
        runChild(@"f4_cancel");
        runChild(@"f_srgb");
        runChild(@"f_srgb_mix");

        P("\n---- TEST G / H: the memoryless promotion of depth targets (engine-patches/0543) ----\n");
        rc |= runChild(@"G_d32");
        rc |= runChild(@"G_ds");
        rc |= runChild(@"G_ms");
        runChild(@"G_d32_res");   // a measurement: a memoryless texture added to the residency set (the engine's res_add)
        runChild(@"G_usage");
        runChild(@"H_tex");
        runChild(@"H_heap");
        runChild(@"H_read");
        runChild(@"H_free");
        runChild(@"H_free_heap");
        runChild(@"H_memless");

        printSummary();
        P("\nexit code (A/B/D/F failures): %d\n", rc);
        return rc;
    }
}
