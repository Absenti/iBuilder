#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include "gpu_wait.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <vector>

namespace {

void write_err(char *buf, size_t cap, const char *msg) {
  if (!buf || cap == 0) return;
  std::snprintf(buf, cap, "%s", msg ? msg : "unknown error");
}

struct VertexIn {
  float pos[4];
  float uv[2];
};

}  // namespace

extern "C" {

int ibuilder_air_oracle_compute(const uint8_t *metallib, size_t len, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) {
      write_err(err_buf, err_cap, "no Metal device available");
      return 1;
    }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    if (!queue) {
      write_err(err_buf, err_cap, "newCommandQueue failed");
      return 1;
    }

    NSError *err = nil;
    dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> airLib = [dev newLibraryWithData:dd error:&err];
    if (!airLib) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newLibraryWithData failed");
      return 2;
    }
    id<MTLFunction> airFn = [airLib newFunctionWithName:@"main0"];
    if (!airFn) {
      write_err(err_buf, err_cap, "AIR main0 not found");
      return 2;
    }
    id<MTLComputePipelineState> airPso = [dev newComputePipelineStateWithFunction:airFn error:&err];
    if (!airPso) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR compute PSO failed");
      return 2;
    }

    NSString *refSrc = @"#include <metal_stdlib>\n"
                        "using namespace metal;\n"
                        "kernel void main0(device const float4* src [[buffer(0)]], device float4* dst [[buffer(1)]], uint gid [[thread_position_in_grid]]) {\n"
                        "    dst[gid] = src[gid] * 2.0;\n"
                        "}\n";
    id<MTLLibrary> refLib = [dev newLibraryWithSource:refSrc options:[MTLCompileOptions new] error:&err];
    if (!refLib) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref compile failed");
      return 3;
    }
    id<MTLComputePipelineState> refPso = [dev newComputePipelineStateWithFunction:[refLib newFunctionWithName:@"main0"] error:&err];
    if (!refPso) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref compute PSO failed");
      return 3;
    }

    const NSUInteger count = 1024;
    const NSUInteger bytes = count * sizeof(float) * 4;
    id<MTLBuffer> inBuf = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> outAir = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> outRef = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    auto *inPtr = static_cast<float *>([inBuf contents]);
    for (NSUInteger i = 0; i < count * 4; ++i) {
      inPtr[i] = static_cast<float>(i % 97) * 0.25f - 5.0f;
    }

    auto run = [&](id<MTLComputePipelineState> pso, id<MTLBuffer> outBuf) -> bool {
      id<MTLCommandBuffer> cb = [queue commandBuffer];
      id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
      [enc setComputePipelineState:pso];
      [enc setBuffer:inBuf offset:0 atIndex:0];
      [enc setBuffer:outBuf offset:0 atIndex:1];
      NSUInteger tg = std::min<NSUInteger>(pso.maxTotalThreadsPerThreadgroup, 256);
      [enc dispatchThreadgroups:MTLSizeMake((count + tg - 1) / tg, 1, 1) threadsPerThreadgroup:MTLSizeMake(tg, 1, 1)];
      [enc endEncoding];
      [cb commit];
      wait_bounded(cb);
      return cb.status == MTLCommandBufferStatusCompleted;
    };

    if (!run(airPso, outAir) || !run(refPso, outRef)) {
      write_err(err_buf, err_cap, "compute GPU execution failed");
      return 4;
    }

    const auto *pAir = static_cast<const float *>([outAir contents]);
    const auto *pRef = static_cast<const float *>([outRef contents]);
    for (NSUInteger i = 0; i < count * 4; ++i) {
      if (std::fabs(pAir[i] - pRef[i]) > 1e-5f || std::isnan(pAir[i])) {
        char msg[160];
        std::snprintf(msg, sizeof(msg), "compute mismatch at %lu: air=%f ref=%f", (unsigned long)i, pAir[i], pRef[i]);
        write_err(err_buf, err_cap, msg);
        return 5;
      }
    }
    return 0;
  }
}

int ibuilder_air_oracle_render(const uint8_t *vs_lib, size_t vs_len,
                               const uint8_t *ps_lib, size_t ps_len,
                               uint8_t yflip, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) {
      write_err(err_buf, err_cap, "no Metal device available");
      return 1;
    }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    if (!queue) {
      write_err(err_buf, err_cap, "newCommandQueue failed");
      return 1;
    }

    NSError *err = nil;
    dispatch_data_t vsData = dispatch_data_create(vs_lib, vs_len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    dispatch_data_t psData = dispatch_data_create(ps_lib, ps_len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> airVsLib = [dev newLibraryWithData:vsData error:&err];
    if (!airVsLib) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR VS newLibraryWithData failed");
      return 2;
    }
    id<MTLLibrary> airPsLib = [dev newLibraryWithData:psData error:&err];
    if (!airPsLib) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR PS newLibraryWithData failed");
      return 2;
    }

    MTLFunctionConstantValues *fcv = [MTLFunctionConstantValues new];
    bool flipVal = (yflip != 0);
    [fcv setConstantValue:&flipVal type:MTLDataTypeBool atIndex:0];

    id<MTLFunction> airVsFn = [airVsLib newFunctionWithName:@"main0"];
    id<MTLFunction> airPsFn = [airPsLib newFunctionWithName:@"main0" constantValues:fcv error:&err];
    if (!airVsFn || !airPsFn) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR VS/PS specialization failed");
      return 2;
    }

    NSString *refVsSrc = @"#include <metal_stdlib>\n"
                          "using namespace metal;\n"
                          "struct main0_in { float4 pos [[attribute(0)]]; float2 uv [[attribute(1)]]; };\n"
                          "struct main0_out { float4 gl_Position [[position]]; float2 v_uv [[user(locn0)]]; };\n"
                          "vertex main0_out main0(main0_in in [[stage_in]], constant float4& u [[buffer(0)]]) {\n"
                          "    main0_out out = {};\n"
                          "    out.gl_Position = in.pos + u;\n"
                          "    out.v_uv = in.uv;\n"
                          "    return out;\n"
                          "}\n";
    NSString *refPsSrc = @"#include <metal_stdlib>\n"
                          "using namespace metal;\n"
                          "constant bool DM_YFLIP [[function_constant(0)]];\n"
                          "struct main0_in { float2 v_uv [[user(locn0)]]; };\n"
                          "struct main0_out { float4 col [[color(0)]]; };\n"
                          "fragment main0_out main0(main0_in in [[stage_in]], constant float4& tint [[buffer(0)]]) {\n"
                          "    main0_out out = {};\n"
                          "    float y = DM_YFLIP ? (1.0 - in.v_uv.y) : in.v_uv.y;\n"
                          "    out.col = float4(in.v_uv.x, y, 0.0, 1.0) * tint;\n"
                          "    return out;\n"
                          "}\n";

    id<MTLLibrary> refVsLib = [dev newLibraryWithSource:refVsSrc options:[MTLCompileOptions new] error:&err];
    id<MTLLibrary> refPsLib = [dev newLibraryWithSource:refPsSrc options:[MTLCompileOptions new] error:&err];
    if (!refVsLib || !refPsLib) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref render compile failed");
      return 3;
    }
    id<MTLFunction> refVsFn = [refVsLib newFunctionWithName:@"main0"];
    id<MTLFunction> refPsFn = [refPsLib newFunctionWithName:@"main0" constantValues:fcv error:&err];
    if (!refVsFn || !refPsFn) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref specialization failed");
      return 3;
    }

    MTLVertexDescriptor *vdesc = [MTLVertexDescriptor new];
    vdesc.attributes[0].format = MTLVertexFormatFloat4;
    vdesc.attributes[0].offset = 0;
    vdesc.attributes[0].bufferIndex = 1;
    vdesc.attributes[1].format = MTLVertexFormatFloat2;
    vdesc.attributes[1].offset = 16;
    vdesc.attributes[1].bufferIndex = 1;
    vdesc.layouts[1].stride = sizeof(VertexIn);

    auto makePso = [&](id<MTLFunction> vs, id<MTLFunction> ps) -> id<MTLRenderPipelineState> {
      MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
      d.vertexFunction = vs;
      d.fragmentFunction = ps;
      d.vertexDescriptor = vdesc;
      d.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
      return [dev newRenderPipelineStateWithDescriptor:d error:&err];
    };

    id<MTLRenderPipelineState> airPso = makePso(airVsFn, airPsFn);
    if (!airPso) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR render PSO failed");
      return 2;
    }
    id<MTLRenderPipelineState> refPso = makePso(refVsFn, refPsFn);
    if (!refPso) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref render PSO failed");
      return 3;
    }

    const VertexIn quad[6] = {
        {{-1.0f, -1.0f, 0.0f, 1.0f}, {0.0f, 0.0f}},
        {{ 1.0f, -1.0f, 0.0f, 1.0f}, {1.0f, 0.0f}},
        {{-1.0f,  1.0f, 0.0f, 1.0f}, {0.0f, 1.0f}},
        {{-1.0f,  1.0f, 0.0f, 1.0f}, {0.0f, 1.0f}},
        {{ 1.0f, -1.0f, 0.0f, 1.0f}, {1.0f, 0.0f}},
        {{ 1.0f,  1.0f, 0.0f, 1.0f}, {1.0f, 1.0f}},
    };
    id<MTLBuffer> vbuf = [dev newBufferWithBytes:quad length:sizeof(quad) options:MTLResourceStorageModeShared];
    const float vsUniform[4] = {0.0f, 0.0f, 0.0f, 0.0f};
    const float psTint[4] = {1.0f, 0.8f, 0.5f, 1.0f};

    const NSUInteger size = 64;
    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:size height:size mipmapped:NO];
    td.storageMode = MTLStorageModeShared;
    td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    id<MTLTexture> dstAir = [dev newTextureWithDescriptor:td];
    id<MTLTexture> dstRef = [dev newTextureWithDescriptor:td];

    auto draw = [&](id<MTLRenderPipelineState> pso, id<MTLTexture> target) -> bool {
      MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
      rp.colorAttachments[0].texture = target;
      rp.colorAttachments[0].loadAction = MTLLoadActionClear;
      rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
      rp.colorAttachments[0].storeAction = MTLStoreActionStore;
      id<MTLCommandBuffer> cb = [queue commandBuffer];
      id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
      [enc setRenderPipelineState:pso];
      [enc setVertexBytes:vsUniform length:sizeof(vsUniform) atIndex:0];
      [enc setVertexBuffer:vbuf offset:0 atIndex:1];
      [enc setFragmentBytes:psTint length:sizeof(psTint) atIndex:0];
      [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
      [enc endEncoding];
      [cb commit];
      wait_bounded(cb);
      return cb.status == MTLCommandBufferStatusCompleted;
    };

    if (!draw(airPso, dstAir) || !draw(refPso, dstRef)) {
      write_err(err_buf, err_cap, "render GPU execution failed");
      return 4;
    }

    std::vector<uint8_t> pixAir(size * size * 4);
    std::vector<uint8_t> pixRef(size * size * 4);
    [dstAir getBytes:pixAir.data() bytesPerRow:size * 4 fromRegion:MTLRegionMake2D(0, 0, size, size) mipmapLevel:0];
    [dstRef getBytes:pixRef.data() bytesPerRow:size * 4 fromRegion:MTLRegionMake2D(0, 0, size, size) mipmapLevel:0];

    bool anyNonBlack = false;
    for (size_t i = 0; i < pixAir.size(); ++i) {
      if ((i % 4) != 3 && pixAir[i] > 10) anyNonBlack = true;
      int diff = std::abs(static_cast<int>(pixAir[i]) - static_cast<int>(pixRef[i]));
      if (diff > 1) {
        char msg[160];
        std::snprintf(msg, sizeof(msg), "pixel mismatch at byte %zu: air=%u ref=%u", i, pixAir[i], pixRef[i]);
        write_err(err_buf, err_cap, msg);
        return 5;
      }
    }
    if (!anyNonBlack) {
      write_err(err_buf, err_cap, "rendered frame is unexpectedly black");
      return 6;
    }

    // Verify yflip actually affects top-left vs bottom-left green channel (y coordinate):
    // In Metal NDC, pos.y=+1 (uv.y=1) is row 0 (top), so without yflip topLeftG > botLeftG.
    const uint8_t topLeftG = pixAir[1];
    const uint8_t botLeftG = pixAir[(size - 1) * size * 4 + 1];
    if (flipVal ? (topLeftG >= botLeftG) : (topLeftG <= botLeftG)) {
      char msg[160];
      std::snprintf(msg, sizeof(msg), "yflip=%d did not invert G channel (top=%u bot=%u)", (int)flipVal, topLeftG, botLeftG);
      write_err(err_buf, err_cap, msg);
      return 7;
    }
    return 0;
  }
}

// Draws `n_verts` float4 positions (vertex attribute 0, buffer 30, triangle list) into a `size` x `size` RGBA8 target
// cleared to (0, 0, 0, 0) and reads the pixels back into `out_rgba` (size * size * 4 bytes). The vertex function is
// `vs_entry` of the `.metallib` `vs_lib` when it is non-null, else `main0` of the MSL source `vs_msl`; the fragment
// function is `main0` of the MSL source `ps_msl` (the shape the MSL path produces). Pipeline-state creation failing
// (e.g. a vertex output a fragment input does not find) is rc 3 with Metal's message.
int ibuilder_air_oracle_render_pixels(const uint8_t *vs_lib, size_t vs_len, const char *vs_entry,
                                      const char *vs_msl, const char *ps_msl,
                                      const float *verts, size_t n_verts, uint32_t size,
                                      uint8_t *out_rgba, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device available"); return 1; }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    NSError *err = nil;
    id<MTLFunction> vsFn = nil;
    if (vs_lib) {
      dispatch_data_t dd = dispatch_data_create(vs_lib, vs_len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
      id<MTLLibrary> lib = [dev newLibraryWithData:dd error:&err];
      if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "VS newLibraryWithData failed"); return 2; }
      vsFn = [lib newFunctionWithName:@(vs_entry && *vs_entry ? vs_entry : "main0")];
    } else {
      id<MTLLibrary> lib = [dev newLibraryWithSource:@(vs_msl) options:[MTLCompileOptions new] error:&err];
      if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "VS MSL compile failed"); return 2; }
      vsFn = [lib newFunctionWithName:@"main0"];
    }
    id<MTLLibrary> psLib = [dev newLibraryWithSource:@(ps_msl) options:[MTLCompileOptions new] error:&err];
    if (!psLib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "PS MSL compile failed"); return 2; }
    id<MTLFunction> psFn = [psLib newFunctionWithName:@"main0"];
    if (!vsFn || !psFn) { write_err(err_buf, err_cap, "vertex or fragment function not found"); return 2; }

    MTLVertexDescriptor *vdesc = [MTLVertexDescriptor new];
    vdesc.attributes[0].format = MTLVertexFormatFloat4;
    vdesc.attributes[0].offset = 0;
    vdesc.attributes[0].bufferIndex = 30;
    vdesc.layouts[30].stride = 16;
    MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
    d.vertexFunction = vsFn;
    d.fragmentFunction = psFn;
    d.vertexDescriptor = vdesc;
    d.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    id<MTLRenderPipelineState> pso = [dev newRenderPipelineStateWithDescriptor:d error:&err];
    if (!pso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "render PSO failed"); return 3; }

    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:size height:size mipmapped:NO];
    td.storageMode = MTLStorageModeShared;
    td.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    id<MTLTexture> dst = [dev newTextureWithDescriptor:td];
    id<MTLBuffer> vbuf = [dev newBufferWithBytes:verts length:std::max<size_t>(n_verts * 16, 16) options:MTLResourceStorageModeShared];
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = dst;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 0);
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pso];
    [enc setVertexBuffer:vbuf offset:0 atIndex:30];
    [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:n_verts];
    [enc endEncoding];
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) { write_err(err_buf, err_cap, "render GPU execution failed"); return 4; }
    [dst getBytes:out_rgba bytesPerRow:size * 4 fromRegion:MTLRegionMake2D(0, 0, size, size) mipmapLevel:0];
    return 0;
  }
}

int ibuilder_air_oracle_compute_vs_msl(const uint8_t *metallib, size_t len, const char *ref_msl,
                                       char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    NSError *err = nil;

    dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> airLib = [dev newLibraryWithData:dd error:&err];
    if (!airLib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newLibraryWithData failed"); return 2; }
    id<MTLFunction> airFn = [airLib newFunctionWithName:@"main0"];
    if (!airFn) { write_err(err_buf, err_cap, "AIR main0 not found"); return 2; }
    id<MTLComputePipelineState> airPso = [dev newComputePipelineStateWithFunction:airFn error:&err];
    if (!airPso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR PSO failed"); return 2; }

    id<MTLLibrary> refLib = [dev newLibraryWithSource:@(ref_msl) options:[MTLCompileOptions new] error:&err];
    if (!refLib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref compile failed"); return 3; }
    id<MTLComputePipelineState> refPso = [dev newComputePipelineStateWithFunction:[refLib newFunctionWithName:@"main0"] error:&err];
    if (!refPso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref PSO failed"); return 3; }

    const NSUInteger count = 1024;
    const NSUInteger bytes = count * sizeof(float) * 4;
    id<MTLBuffer> inBuf = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> outAir = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> outRef = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    auto *inPtr = static_cast<float *>([inBuf contents]);
    for (NSUInteger i = 0; i < count * 4; ++i) inPtr[i] = static_cast<float>(i % 97) * 0.13f - 3.0f;

    auto run = [&](id<MTLComputePipelineState> pso, id<MTLBuffer> outBuf) -> bool {
      id<MTLCommandBuffer> cb = [queue commandBuffer];
      id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
      [enc setComputePipelineState:pso];
      [enc setBuffer:inBuf offset:0 atIndex:0];
      [enc setBuffer:outBuf offset:0 atIndex:1];
      NSUInteger tg = std::min<NSUInteger>(pso.maxTotalThreadsPerThreadgroup, 256);
      [enc dispatchThreadgroups:MTLSizeMake((count + tg - 1) / tg, 1, 1) threadsPerThreadgroup:MTLSizeMake(tg, 1, 1)];
      [enc endEncoding];
      [cb commit];
      wait_bounded(cb);
      return cb.status == MTLCommandBufferStatusCompleted;
    };

    if (!run(airPso, outAir) || !run(refPso, outRef)) {
      write_err(err_buf, err_cap, "compute GPU execution failed");
      return 4;
    }

    const auto *pAir = static_cast<const float *>([outAir contents]);
    const auto *pRef = static_cast<const float *>([outRef contents]);
    for (NSUInteger i = 0; i < count * 4; ++i) {
      if (std::fabs(pAir[i] - pRef[i]) > 1e-4f || std::isnan(pAir[i])) {
        char msg[160];
        std::snprintf(msg, sizeof(msg), "compute mismatch at %lu: air=%f ref=%f", (unsigned long)i, pAir[i], pRef[i]);
        write_err(err_buf, err_cap, msg);
        return 5;
      }
    }
    return 0;
  }
}

// Runs a compute kernel `main0(device const float4* src [[buffer(0)]], device float4* dst [[buffer(1)]], uint gid)` over
// `n_vec4` threads and copies `dst` into `out`. Exactly one of `metallib` (a translated AIR library) or `msl_src`
// (reference MSL, compiled with default options) must be given. The buffers are padded to a whole number of
// threadgroups (pad lanes read zeros), so a kernel without a bounds check stays in bounds.
int ibuilder_air_oracle_run_compute(const uint8_t *metallib, size_t len, const char *msl_src,
                                    const float *input, size_t n_vec4, float *out,
                                    char *err_buf, size_t err_cap) {
  @autoreleasepool {
    if ((metallib == nullptr) == (msl_src == nullptr) || !input || !out || n_vec4 == 0) {
      write_err(err_buf, err_cap, "run_compute: pass exactly one of metallib / msl_src, and non-empty buffers");
      return 1;
    }
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    NSError *err = nil;
    id<MTLLibrary> lib = nil;
    if (metallib) {
      dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
      lib = [dev newLibraryWithData:dd error:&err];
    } else {
      lib = [dev newLibraryWithSource:@(msl_src) options:[MTLCompileOptions new] error:&err];
    }
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "library load/compile failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@"main0"];
    if (!fn) { write_err(err_buf, err_cap, "main0 not found"); return 2; }
    id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
    if (!pso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed"); return 3; }

    const NSUInteger tg = std::min<NSUInteger>(pso.maxTotalThreadsPerThreadgroup, 64);
    const NSUInteger groups = (n_vec4 + tg - 1) / tg;
    const NSUInteger padded = groups * tg;
    const NSUInteger bytes = padded * sizeof(float) * 4;
    id<MTLBuffer> inBuf = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    id<MTLBuffer> outBuf = [dev newBufferWithLength:bytes options:MTLResourceStorageModeShared];
    std::memset([inBuf contents], 0, bytes);
    std::memset([outBuf contents], 0, bytes);
    std::memcpy([inBuf contents], input, n_vec4 * sizeof(float) * 4);

    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:pso];
    [enc setBuffer:inBuf offset:0 atIndex:0];
    [enc setBuffer:outBuf offset:0 atIndex:1];
    [enc dispatchThreadgroups:MTLSizeMake(groups, 1, 1) threadsPerThreadgroup:MTLSizeMake(tg, 1, 1)];
    [enc endEncoding];
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) {
      write_err(err_buf, err_cap, "compute GPU execution failed");
      return 4;
    }
    std::memcpy(out, [outBuf contents], n_vec4 * sizeof(float) * 4);
    return 0;
  }
}

int ibuilder_air_oracle_render_textured(const uint8_t *vs_lib, size_t vs_len,
                                        const uint8_t *ps_lib, size_t ps_len,
                                        const char *ref_vs_msl, const char *ref_ps_msl,
                                        uint8_t use_arg_buffer, uint8_t has_spec_const, uint8_t spec_bool,
                                        char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    NSError *err = nil;

    dispatch_data_t vsData = dispatch_data_create(vs_lib, vs_len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    dispatch_data_t psData = dispatch_data_create(ps_lib, ps_len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> airVsLib = [dev newLibraryWithData:vsData error:&err];
    if (!airVsLib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR VS load failed"); return 2; }
    id<MTLLibrary> airPsLib = [dev newLibraryWithData:psData error:&err];
    if (!airPsLib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR PS load failed"); return 2; }

    id<MTLLibrary> refVsLib = [dev newLibraryWithSource:@(ref_vs_msl) options:[MTLCompileOptions new] error:&err];
    if (!refVsLib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref VS compile failed"); return 3; }
    id<MTLLibrary> refPsLib = [dev newLibraryWithSource:@(ref_ps_msl) options:[MTLCompileOptions new] error:&err];
    if (!refPsLib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref PS compile failed"); return 3; }

    id<MTLFunction> airVsFn = [airVsLib newFunctionWithName:@"main0"];
    id<MTLFunction> refVsFn = [refVsLib newFunctionWithName:@"main0"];
    id<MTLFunction> airPsFn = nil;
    id<MTLFunction> refPsFn = nil;
    if (has_spec_const) {
      MTLFunctionConstantValues *fcv = [MTLFunctionConstantValues new];
      bool bv = (spec_bool != 0);
      [fcv setConstantValue:&bv type:MTLDataTypeBool atIndex:0];
      airPsFn = [airPsLib newFunctionWithName:@"main0" constantValues:fcv error:&err];
      if (!airPsFn) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR PS spec failed"); return 2; }
      refPsFn = [refPsLib newFunctionWithName:@"main0" constantValues:fcv error:&err];
      if (!refPsFn) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref PS spec failed"); return 3; }
    } else {
      airPsFn = [airPsLib newFunctionWithName:@"main0"];
      refPsFn = [refPsLib newFunctionWithName:@"main0"];
    }

    MTLVertexDescriptor *vdesc = [MTLVertexDescriptor new];
    vdesc.attributes[0].format = MTLVertexFormatFloat4;
    vdesc.attributes[0].offset = 0;
    vdesc.attributes[0].bufferIndex = 1;
    vdesc.attributes[1].format = MTLVertexFormatFloat2;
    vdesc.attributes[1].offset = 16;
    vdesc.attributes[1].bufferIndex = 1;
    vdesc.layouts[1].stride = sizeof(VertexIn);

    auto makePso = [&](id<MTLFunction> vs, id<MTLFunction> ps) -> id<MTLRenderPipelineState> {
      MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
      d.vertexFunction = vs;
      d.fragmentFunction = ps;
      d.vertexDescriptor = vdesc;
      d.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
      return [dev newRenderPipelineStateWithDescriptor:d error:&err];
    };
    id<MTLRenderPipelineState> airPso = makePso(airVsFn, airPsFn);
    if (!airPso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "AIR render PSO failed"); return 2; }
    id<MTLRenderPipelineState> refPso = makePso(refVsFn, refPsFn);
    if (!refPso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "ref render PSO failed"); return 3; }

    const VertexIn quad[6] = {
        {{-1.0f, -1.0f, 0.0f, 1.0f}, {0.0f, 0.0f}},
        {{ 1.0f, -1.0f, 0.0f, 1.0f}, {1.0f, 0.0f}},
        {{-1.0f,  1.0f, 0.0f, 1.0f}, {0.0f, 1.0f}},
        {{-1.0f,  1.0f, 0.0f, 1.0f}, {0.0f, 1.0f}},
        {{ 1.0f, -1.0f, 0.0f, 1.0f}, {1.0f, 0.0f}},
        {{ 1.0f,  1.0f, 0.0f, 1.0f}, {1.0f, 1.0f}},
    };
    id<MTLBuffer> vbuf = [dev newBufferWithBytes:quad length:sizeof(quad) options:MTLResourceStorageModeShared];
    const float uboVals[4] = {0.9f, 0.7f, 0.5f, 1.0f};
    id<MTLBuffer> uboBuf = [dev newBufferWithBytes:uboVals length:sizeof(uboVals) options:MTLResourceStorageModeShared];

    const NSUInteger size = 64;
    MTLTextureDescriptor *inTd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:size height:size mipmapped:YES];
    inTd.storageMode = MTLStorageModeShared;
    inTd.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> srcTex = [dev newTextureWithDescriptor:inTd];
    std::vector<uint8_t> texBytes(size * size * 4);
    for (NSUInteger y = 0; y < size; ++y) {
      for (NSUInteger x = 0; x < size; ++x) {
        size_t i = (y * size + x) * 4;
        texBytes[i] = static_cast<uint8_t>((x * 255) / (size - 1));
        texBytes[i + 1] = static_cast<uint8_t>((y * 255) / (size - 1));
        texBytes[i + 2] = 180;
        // Leave top-left 16x16 corner transparent to exercise discard_fragment
        texBytes[i + 3] = (x < 16 && y < 16) ? 0 : 255;
      }
    }
    [srcTex replaceRegion:MTLRegionMake2D(0, 0, size, size) mipmapLevel:0 withBytes:texBytes.data() bytesPerRow:size * 4];
    // The smaller mips have a colour of their own: a wrong derivative shows as a wrong colour.
    for (NSUInteger level = 1, w = size / 2; level < srcTex.mipmapLevelCount; ++level, w /= 2) {
      std::vector<uint8_t> mip(w * w * 4, static_cast<uint8_t>(255 - 30 * level));
      [srcTex replaceRegion:MTLRegionMake2D(0, 0, w, w) mipmapLevel:level withBytes:mip.data() bytesPerRow:w * 4];
    }

    MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
    sd.minFilter = MTLSamplerMinMagFilterLinear;
    sd.magFilter = MTLSamplerMinMagFilterLinear;
    sd.mipFilter = MTLSamplerMipFilterNearest;
    sd.supportArgumentBuffers = YES;
    id<MTLSamplerState> smp = [dev newSamplerStateWithDescriptor:sd];

    id<MTLBuffer> argBuf = nil;
    if (use_arg_buffer) {
      id<MTLArgumentEncoder> argEnc = [refPsFn newArgumentEncoderWithBufferIndex:0];
      argBuf = [dev newBufferWithLength:argEnc.encodedLength options:MTLResourceStorageModeShared];
      [argEnc setArgumentBuffer:argBuf offset:0];
      [argEnc setBuffer:uboBuf offset:0 atIndex:0];
      [argEnc setTexture:srcTex atIndex:1];
      [argEnc setSamplerState:smp atIndex:2];
    }

    MTLTextureDescriptor *outTd = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm width:size height:size mipmapped:NO];
    outTd.storageMode = MTLStorageModeShared;
    outTd.usage = MTLTextureUsageRenderTarget | MTLTextureUsageShaderRead;
    id<MTLTexture> dstAir = [dev newTextureWithDescriptor:outTd];
    id<MTLTexture> dstRef = [dev newTextureWithDescriptor:outTd];

    auto draw = [&](id<MTLRenderPipelineState> pso, id<MTLTexture> target) -> bool {
      MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
      rp.colorAttachments[0].texture = target;
      rp.colorAttachments[0].loadAction = MTLLoadActionClear;
      rp.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
      rp.colorAttachments[0].storeAction = MTLStoreActionStore;
      id<MTLCommandBuffer> cb = [queue commandBuffer];
      id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
      [enc setRenderPipelineState:pso];
      [enc setVertexBuffer:vbuf offset:0 atIndex:1];
      if (use_arg_buffer) {
        [enc useResource:srcTex usage:MTLResourceUsageRead stages:MTLRenderStageFragment];
        [enc useResource:uboBuf usage:MTLResourceUsageRead stages:MTLRenderStageFragment];
        [enc setFragmentBuffer:argBuf offset:0 atIndex:0];
      } else {
        [enc setFragmentTexture:srcTex atIndex:0];
        [enc setFragmentSamplerState:smp atIndex:1];
        [enc setFragmentBuffer:uboBuf offset:0 atIndex:2];
      }
      [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6];
      [enc endEncoding];
      [cb commit];
      wait_bounded(cb);
      return cb.status == MTLCommandBufferStatusCompleted;
    };

    if (!draw(airPso, dstAir) || !draw(refPso, dstRef)) {
      write_err(err_buf, err_cap, "textured render GPU execution failed");
      return 4;
    }

    std::vector<uint8_t> pixAir(size * size * 4), pixRef(size * size * 4);
    [dstAir getBytes:pixAir.data() bytesPerRow:size * 4 fromRegion:MTLRegionMake2D(0, 0, size, size) mipmapLevel:0];
    [dstRef getBytes:pixRef.data() bytesPerRow:size * 4 fromRegion:MTLRegionMake2D(0, 0, size, size) mipmapLevel:0];

    bool anyNonBlack = false;
    for (size_t i = 0; i < pixAir.size(); ++i) {
      if ((i % 4) != 3 && pixAir[i] > 10) anyNonBlack = true;
      if (std::abs(static_cast<int>(pixAir[i]) - static_cast<int>(pixRef[i])) > 1) {
        char msg[160];
        std::snprintf(msg, sizeof(msg), "textured pixel mismatch at byte %zu: air=%u ref=%u", i, pixAir[i], pixRef[i]);
        write_err(err_buf, err_cap, msg);
        return 5;
      }
    }
    if (!anyNonBlack) {
      write_err(err_buf, err_cap, "textured frame is unexpectedly black");
      return 6;
    }
    return 0;
  }
}

int ibuilder_air_oracle_load_metallib(const uint8_t *buf, size_t len,
                                      const char *entry_name, uint8_t is_compute,
                                      char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    NSError *err = nil;
    dispatch_data_t data = dispatch_data_create(buf, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> lib = [dev newLibraryWithData:data error:&err];
    if (!lib) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newLibraryWithData failed");
      return 2;
    }
    NSString *ename = entry_name && *entry_name ? @(entry_name) : @"main0";
    id<MTLFunction> fn = [lib newFunctionWithName:ename];
    if (!fn) {
      MTLFunctionConstantValues *fcv = [MTLFunctionConstantValues new];
      fn = [lib newFunctionWithName:ename constantValues:fcv error:&err];
    }
    if (!fn) {
      write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newFunctionWithName failed");
      return 3;
    }
    if (is_compute) {
      id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
      if (!pso) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newComputePipelineStateWithFunction failed");
        return 4;
      }
    }
    return 0;
  }
}

int ibuilder_air_oracle_verify_pso(const uint8_t *metallib, size_t len,
                                   const char *entry_name, int32_t expected_argbuf0_bytes,
                                   char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device available"); return 1; }
    NSError *err = nil;
    dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> lib = [dev newLibraryWithData:dd error:&err];
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newLibraryWithData failed"); return 2; }
    NSString *ename = entry_name && *entry_name ? @(entry_name) : @"main0";
    id<MTLFunction> raw_fn = [lib newFunctionWithName:ename];
    if (!raw_fn) { write_err(err_buf, err_cap, "newFunctionWithName failed"); return 3; }

    id<MTLFunction> fn = raw_fn;
    NSDictionary<NSString *, MTLFunctionConstant *> *fcs = raw_fn.functionConstantsDictionary;
    if (fcs.count > 0) {
      BOOL has_required = NO;
      for (NSString *k in fcs) {
        if (fcs[k].required) { has_required = YES; break; }
      }
      MTLFunctionConstantValues *cv = [MTLFunctionConstantValues new];
      if (has_required) {
        for (NSString *k in fcs) {
          MTLFunctionConstant *fc = fcs[k];
          if (fc.type == MTLDataTypeBool) {
            BOOL v = [k isEqualToString:@"OM_0_0"] ? YES : NO;
            [cv setConstantValue:&v type:MTLDataTypeBool atIndex:fc.index];
          } else if (fc.type == MTLDataTypeInt) {
            int32_t v = -1;
            [cv setConstantValue:&v type:MTLDataTypeInt atIndex:fc.index];
          }
        }
      }
      fn = [lib newFunctionWithName:ename constantValues:cv error:&err];
      if (!fn) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "FC specialization failed");
        return 4;
      }
      // The constants nvn_mtl.m sets (fn_load, fn_off) must specialize too: 216, 218, 219 and 223 to true, the blend words 217 and 221 to 0
      NSDictionary<NSString *, NSNumber *> *host = @{@"dm_border_off": @216, @"dm_pool_mark_off": @218, @"dm_sparse_off": @219,
                                                     @"dm_sb_fits": @223, @"dm_bz_fc": @217, @"dm_rop_fc": @221};
      BOOL any_host = NO;
      for (NSString *k in host) any_host = any_host || fcs[k];
      if (any_host) {
        MTLFunctionConstantValues *off_cv = [cv copy];
        BOOL yes = YES;
        uint32_t none = 0;
        for (NSString *k in host) {
          MTLFunctionConstant *fc = fcs[k];
          if (!fc) continue;
          BOOL word = [k isEqualToString:@"dm_bz_fc"] || [k isEqualToString:@"dm_rop_fc"];
          MTLDataType type = word ? MTLDataTypeUInt : MTLDataTypeBool;
          if (fc.type != type || fc.index != host[k].unsignedIntegerValue || fc.required) {
            write_err(err_buf, err_cap, "a host function constant has another type or index, or is required");
            return 4;
          }
          [off_cv setConstantValue:word ? (const void *)&none : (const void *)&yes type:type atIndex:fc.index];
        }
        id<MTLFunction> off_fn = [lib newFunctionWithName:ename constantValues:off_cv error:&err];
        if (!off_fn) {
          write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "host FC specialization failed");
          return 4;
        }
      }
    }

    if (expected_argbuf0_bytes > 0) {
      id<MTLArgumentEncoder> ae = [fn newArgumentEncoderWithBufferIndex:0];
      if (!ae || (int32_t)ae.encodedLength != expected_argbuf0_bytes) {
        char msg[160];
        std::snprintf(msg, sizeof(msg), "argbuf0 encodedLength=%lu != expected %d",
                      (unsigned long)(ae ? ae.encodedLength : 0), expected_argbuf0_bytes);
        write_err(err_buf, err_cap, msg);
        return 5;
      }
    }

    if (fn.functionType == MTLFunctionTypeKernel) {
      id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
      if (!pso) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed");
        return 6;
      }
    } else if (fn.functionType == MTLFunctionTypeVertex) {
      MTLRenderPipelineDescriptor *rpd = [MTLRenderPipelineDescriptor new];
      rpd.vertexFunction = fn;
      if (fn.vertexAttributes.count > 0) {
        MTLVertexDescriptor *vd = [MTLVertexDescriptor new];
        for (MTLVertexAttribute *a in fn.vertexAttributes) {
          if (a.attributeIndex < 31) {
            MTLVertexFormat fmt = MTLVertexFormatFloat4;
            if (a.attributeType == MTLDataTypeInt4) fmt = MTLVertexFormatInt4;
            else if (a.attributeType == MTLDataTypeUInt4) fmt = MTLVertexFormatUInt4;
            else if (a.attributeType == MTLDataTypeFloat) fmt = MTLVertexFormatFloat;
            else if (a.attributeType == MTLDataTypeFloat2) fmt = MTLVertexFormatFloat2;
            else if (a.attributeType == MTLDataTypeFloat3) fmt = MTLVertexFormatFloat3;
            else if (a.attributeType == MTLDataTypeInt) fmt = MTLVertexFormatInt;
            else if (a.attributeType == MTLDataTypeUInt) fmt = MTLVertexFormatUInt;
            vd.attributes[a.attributeIndex].format = fmt;
            vd.attributes[a.attributeIndex].offset = 0;
            vd.attributes[a.attributeIndex].bufferIndex = 16;
          }
        }
        vd.layouts[16].stride = 16;
        rpd.vertexDescriptor = vd;
      }
      rpd.colorAttachments[0].pixelFormat = MTLPixelFormatBGRA8Unorm;
      id<MTLRenderPipelineState> pso = [dev newRenderPipelineStateWithDescriptor:rpd error:&err];
      if (!pso) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "vertex PSO failed");
        return 6;
      }
    } else if (fn.functionType == MTLFunctionTypeFragment) {
      static id<MTLFunction> dummy_vs = nil;
      static dispatch_once_t once;
      dispatch_once(&once, ^{
        NSMutableString *src = [NSMutableString stringWithString:
            @"#include <metal_stdlib>\nusing namespace metal;\nstruct V { float4 p [[position]];\n"];
        for (int i = 0; i < 31; ++i) {
          [src appendFormat:@"  float4 v%d [[user(locn%d)]];\n", i, i];
        }
        [src appendString:@"};\nvertex V vmain() { V o; o.p = float4(0,0,0,1); return o; }\n"];
        NSError *ve = nil;
        id<MTLLibrary> vl = [dev newLibraryWithSource:src options:nil error:&ve];
        if (vl) dummy_vs = [vl newFunctionWithName:@"vmain"];
      });
      MTLRenderPipelineDescriptor *rpd = [MTLRenderPipelineDescriptor new];
      rpd.vertexFunction = dummy_vs;
      rpd.fragmentFunction = fn;
      for (int i = 0; i < 8; ++i) rpd.colorAttachments[i].pixelFormat = MTLPixelFormatBGRA8Unorm;
      rpd.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
      id<MTLRenderPipelineState> pso = [dev newRenderPipelineStateWithDescriptor:rpd error:&err];
      if (!pso) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "fragment PSO failed");
        return 6;
      }
    }
    return 0;
  }
}

int ibuilder_air_oracle_compute_u32_atomics(const uint8_t *metallib, size_t len,
                                            uint32_t expected0, uint32_t expected1,
                                            char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device available"); return 1; }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    if (!queue) { write_err(err_buf, err_cap, "newCommandQueue failed"); return 1; }
    NSError *err = nil;
    dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> lib = [dev newLibraryWithData:dd error:&err];
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newLibraryWithData failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@"main0"];
    if (!fn) { write_err(err_buf, err_cap, "AIR main0 not found"); return 2; }
    id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
    if (!pso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed"); return 2; }

    id<MTLBuffer> buf = [dev newBufferWithLength:16 * sizeof(uint32_t) options:MTLResourceStorageModeShared];
    std::memset([buf contents], 0, 16 * sizeof(uint32_t));
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:pso];
    [enc setBuffer:buf offset:0 atIndex:0];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(16, 1, 1)];
    [enc endEncoding];
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) {
      write_err(err_buf, err_cap, cb.error ? cb.error.localizedDescription.UTF8String : "command buffer failed");
      return 3;
    }
    auto *out = static_cast<uint32_t *>([buf contents]);
    if (out[0] != expected0 || out[1] != expected1) {
      char msg[128];
      std::snprintf(msg, sizeof(msg), "atomics mismatch: got (%u, %u), expected (%u, %u)", out[0], out[1], expected0, expected1);
      write_err(err_buf, err_cap, msg);
      return 4;
    }
    return 0;
  }
}

int ibuilder_air_oracle_verify_gs(const uint8_t *metallib, size_t len,
                                  const char *entry_name,
                                  const float *expected_pos4,
                                  char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device available"); return 1; }
    id<MTLCommandQueue> queue = [dev newCommandQueue];
    if (!queue) { write_err(err_buf, err_cap, "newCommandQueue failed"); return 1; }
    NSError *err = nil;
    dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> lib = [dev newLibraryWithData:dd error:&err];
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newLibraryWithData failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@(entry_name)];
    if (!fn) { write_err(err_buf, err_cap, "geometry capture function not found"); return 2; }

    MTLRenderPipelineDescriptor *rpd = [MTLRenderPipelineDescriptor new];
    rpd.vertexFunction = fn;
    rpd.rasterizationEnabled = NO;
    MTLVertexDescriptor *vd = [MTLVertexDescriptor vertexDescriptor];
    for (MTLVertexAttribute *va in fn.vertexAttributes) {
      if (!va.active) continue;
      vd.attributes[va.attributeIndex].format = MTLVertexFormatFloat4;
      vd.attributes[va.attributeIndex].offset = 0;
      vd.attributes[va.attributeIndex].bufferIndex = 30;
    }
    vd.layouts[30].stride = 16;
    rpd.vertexDescriptor = vd;
    id<MTLRenderPipelineState> pso = [dev newRenderPipelineStateWithDescriptor:rpd error:&err];
    if (!pso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "gs PSO failed"); return 3; }

    // Allocate capture destination buffer (2 vertices * stride 8 uints) + dm_gs indirect buffer
    id<MTLBuffer> dstBuf = [dev newBufferWithLength:16 * sizeof(uint32_t) options:MTLResourceStorageModeShared];
    std::memset([dstBuf contents], 0x5a, 16 * sizeof(uint32_t));
    id<MTLBuffer> vbuf = [dev newBufferWithLength:16 * 3 options:MTLResourceStorageModeShared];
    std::memset([vbuf contents], 0, 16 * 3);

    struct DmGs {
      uint64_t dst_addr;
      uint64_t pad0;
      uint32_t info[4];
      uint32_t stride;
      int16_t slot[144];
      uint8_t pad1[12];
    };
    static_assert(sizeof(DmGs) == 336, "DmGs size");
    id<MTLBuffer> gsBuf = [dev newBufferWithLength:sizeof(DmGs) options:MTLResourceStorageModeShared];
    auto *gs = static_cast<DmGs *>([gsBuf contents]);
    std::memset(gs, 0, sizeof(DmGs));
    gs->dst_addr = [dstBuf gpuAddress];
    gs->info[0] = 1; // first vertex = 1 (so vertex 0 is OOB!)
    gs->info[1] = 1; // count = 1 (so vertex 1 is in-bounds, vertex 2 is OOB!)
    gs->info[2] = 0;
    gs->info[3] = 1;
    gs->stride = 8;
    for (int k = 0; k < 144; k++) gs->slot[k] = -1;
    gs->slot[0] = 0;  // pos.x
    gs->slot[1] = 1;  // pos.y
    gs->slot[2] = 2;  // pos.z
    gs->slot[3] = 3;  // pos.w
    gs->slot[4] = 4;  // default 1.0f (0x3f800000)
    gs->slot[23] = 5; // default 1.0f (loc1.w)
    gs->slot[24] = 6; // default 0u (loc2.x)

    MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:4 height:4 mipmapped:NO];
    td.usage = MTLTextureUsageRenderTarget;
    id<MTLTexture> rt = [dev newTextureWithDescriptor:td];
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
    rp.colorAttachments[0].texture = rt;
    rp.colorAttachments[0].loadAction = MTLLoadActionClear;
    rp.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
    [enc setRenderPipelineState:pso];
    [enc setVertexBuffer:vbuf offset:0 atIndex:30];
    [enc setVertexBuffer:gsBuf offset:0 atIndex:13];
    [enc useResource:dstBuf usage:MTLResourceUsageWrite stages:MTLRenderStageVertex];
    [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [enc endEncoding];
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) {
      write_err(err_buf, err_cap, cb.error ? cb.error.localizedDescription.UTF8String : "gs cmdbuf failed");
      return 4;
    }
    auto *out = static_cast<uint32_t *>([dstBuf contents]);
    for (int i = 0; i < 4; i++) {
      uint32_t exp_bits;
      std::memcpy(&exp_bits, &expected_pos4[i], 4);
      if (out[i] != exp_bits) {
        char msg[128];
        std::snprintf(msg, sizeof(msg), "gs word[%d] mismatch: got 0x%08x expected 0x%08x", i, out[i], exp_bits);
        write_err(err_buf, err_cap, msg);
        return 5;
      }
    }
    if (out[4] != 0x3f800000u || out[5] != 0x3f800000u || out[6] != 0u) {
      char msg[128];
      std::snprintf(msg, sizeof(msg), "gs default words mismatch: got (0x%08x, 0x%08x, 0x%08x)", out[4], out[5], out[6]);
      write_err(err_buf, err_cap, msg);
      return 5;
    }
    // Verify vertex 2 (OOB) did not touch out[8]
    if (out[8] != 0x5a5a5a5au) {
      write_err(err_buf, err_cap, "gs OOB vertex wrote past capture range");
      return 5;
    }
    return 0;
  }
}

// Writes "name=argumentIndex\n" for every member of a kernel's spvDescriptorSetBuffer0 (buffer 0), as Metal's pipeline
// reflection reports them, from a metallib (msl == NULL) or from MSL source compiled at run time.
int ibuilder_air_oracle_kernel_argbuf0_ids(const uint8_t *metallib, size_t len, const char *msl,
                                           char *out_buf, size_t out_cap, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device available"); return 1; }
    NSError *err = nil;
    id<MTLLibrary> lib = nil;
    if (msl) {
      lib = [dev newLibraryWithSource:@(msl) options:[MTLCompileOptions new] error:&err];
    } else {
      dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
      lib = [dev newLibraryWithData:dd error:&err];
    }
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "library failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@"main0"];
    if (!fn) { write_err(err_buf, err_cap, "newFunctionWithName failed"); return 3; }
    if (fn.functionConstantsDictionary.count > 0) {
      fn = [lib newFunctionWithName:@"main0" constantValues:[MTLFunctionConstantValues new] error:&err];
      if (!fn) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "FC specialization failed"); return 3; }
    }
    MTLComputePipelineReflection *refl = nil;
    id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn
                                                                       options:MTLPipelineOptionBindingInfo | MTLPipelineOptionBufferTypeInfo
                                                                    reflection:&refl
                                                                         error:&err];
    if (!pso || !refl) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed"); return 4; }
    NSMutableString *out = [NSMutableString string];
    for (id<MTLBinding> b in refl.bindings) {
      if (b.type != MTLBindingTypeBuffer || b.index != 0) continue;
      id<MTLBufferBinding> bb = (id<MTLBufferBinding>)b;
      MTLStructType *st = bb.bufferStructType;
      for (MTLStructMember *mem in st.members) {
        [out appendFormat:@"%@=%lu\n", mem.name, (unsigned long)mem.argumentIndex];
        // an array member also gives its element count (`name[]=n`): its slots are argumentIndex .. argumentIndex + n - 1
        if (mem.dataType == MTLDataTypeArray && mem.arrayType)
          [out appendFormat:@"%@[]=%lu\n", mem.name, (unsigned long)mem.arrayType.arrayLength];
      }
    }
    write_err(out_buf, out_cap, out.UTF8String);
    return 0;
  }
}

// One array of 1x1 2D-array textures and its samplers in a kernel's spvDescriptorSetBuffer0, for
// ibuilder_air_oracle_run_compute_tex_arrays: textures at argument ids tex_id .. tex_id + n - 1, samplers at smp_id ..
// smp_id + n - 1. `depth` 0: MTLPixelFormatRGBA32Float textures (4 floats a texel), a nearest sampler; 1:
// MTLPixelFormatDepth32Float textures (1 float a texel), a nearest sampler comparing LessEqual. `values` holds texture
// 0's layers, then texture 1's, and so on.
struct OracleTexArrayC {
  uint32_t tex_id;
  uint32_t smp_id;
  uint32_t n;
  uint32_t layers;
  uint32_t depth;
  const float *values;
};

// Runs a compute kernel `main0(constant spvDescriptorSetBuffer0& [[buffer(0)]], ...)`, from a metallib or from MSL
// source (exactly one of them), as one 64-thread group. Its argument buffer 0 is encoded through the function's own
// argument encoder (newArgumentEncoderWithBufferIndex:0): every array of `arrays`, a constant buffer of `ubo_len` bytes
// at ubo_id and a device buffer of `out_words` words (zero-filled, copied back) at out_id. The same call on the AIR and
// on the MSL of one shader binds the same resources at the same ids, as the host does.
int ibuilder_air_oracle_run_compute_tex_arrays(const uint8_t *metallib, size_t len, const char *msl_src,
                                               const OracleTexArrayC *arrays, size_t n_arrays, uint32_t ubo_id,
                                               const uint8_t *ubo, size_t ubo_len, uint32_t out_id, uint32_t *out,
                                               size_t out_words, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    if ((metallib == nullptr) == (msl_src == nullptr) || !arrays || !ubo || ubo_len == 0 || !out || out_words == 0) {
      write_err(err_buf, err_cap, "run_compute_tex_arrays: pass exactly one of metallib / msl_src, and non-empty buffers");
      return 1;
    }
    static id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    static id<MTLCommandQueue> queue = [dev newCommandQueue];
    NSError *err = nil;
    id<MTLLibrary> lib = nil;
    if (metallib) {
      dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
      lib = [dev newLibraryWithData:dd error:&err];
    } else {
      lib = [dev newLibraryWithSource:@(msl_src) options:[MTLCompileOptions new] error:&err];
    }
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "library load/compile failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@"main0"];
    if (!fn) { write_err(err_buf, err_cap, "main0 not found"); return 2; }
    id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
    if (!pso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed"); return 3; }
    id<MTLArgumentEncoder> ae = [fn newArgumentEncoderWithBufferIndex:0];
    if (!ae) { write_err(err_buf, err_cap, "no argument encoder for buffer 0"); return 3; }
    id<MTLBuffer> argbuf = [dev newBufferWithLength:std::max<NSUInteger>(ae.encodedLength, 16) options:MTLResourceStorageModeShared];
    [ae setArgumentBuffer:argbuf offset:0];

    std::vector<id<MTLTexture>> textures;
    // an argument buffer does not retain what it encodes: the samplers are kept alive here until the dispatch has completed
    // (a sampler released at the end of its loop iteration was recycled by another thread's run: false mismatches with --jobs N)
    std::vector<id<MTLSamplerState>> samplers;
    id<MTLCommandBuffer> up = [queue commandBuffer];
    id<MTLBlitCommandEncoder> blit = [up blitCommandEncoder];
    std::vector<id<MTLBuffer>> staging;
    for (size_t a = 0; a < n_arrays; ++a) {
      const OracleTexArrayC &ta = arrays[a];
      if (ta.n == 0 || ta.layers == 0 || !ta.values) { write_err(err_buf, err_cap, "run_compute_tex_arrays: empty array"); return 1; }
      const NSUInteger texel = ta.depth ? 4 : 16;
      MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
      sd.minFilter = MTLSamplerMinMagFilterNearest;
      sd.magFilter = MTLSamplerMinMagFilterNearest;
      sd.sAddressMode = sd.tAddressMode = sd.rAddressMode = MTLSamplerAddressModeClampToEdge;
      if (ta.depth) sd.compareFunction = MTLCompareFunctionLessEqual;
      sd.supportArgumentBuffers = YES;
      id<MTLSamplerState> smp = [dev newSamplerStateWithDescriptor:sd];
      if (!smp) { write_err(err_buf, err_cap, "sampler creation failed"); return 1; }
      samplers.push_back(smp);
      id<MTLBuffer> src = [dev newBufferWithBytes:ta.values length:texel * ta.layers * ta.n options:MTLResourceStorageModeShared];
      staging.push_back(src);
      for (uint32_t k = 0; k < ta.n; ++k) {
        MTLTextureDescriptor *td = [MTLTextureDescriptor new];
        td.textureType = MTLTextureType2DArray;
        td.pixelFormat = ta.depth ? MTLPixelFormatDepth32Float : MTLPixelFormatRGBA32Float;
        td.width = 1;
        td.height = 1;
        td.arrayLength = ta.layers;
        td.mipmapLevelCount = 1;
        td.usage = MTLTextureUsageShaderRead;
        td.storageMode = MTLStorageModePrivate;
        id<MTLTexture> tex = [dev newTextureWithDescriptor:td];
        if (!tex) { write_err(err_buf, err_cap, "texture creation failed"); return 1; }
        for (uint32_t l = 0; l < ta.layers; ++l) {
          [blit copyFromBuffer:src sourceOffset:texel * (static_cast<NSUInteger>(k) * ta.layers + l) sourceBytesPerRow:texel
                 sourceBytesPerImage:texel sourceSize:MTLSizeMake(1, 1, 1) toTexture:tex destinationSlice:l
                    destinationLevel:0 destinationOrigin:MTLOriginMake(0, 0, 0)];
        }
        [ae setTexture:tex atIndex:ta.tex_id + k];
        [ae setSamplerState:smp atIndex:ta.smp_id + k];
        textures.push_back(tex);
      }
    }
    [blit endEncoding];
    [up commit];
    wait_bounded(up);
    if (up.status != MTLCommandBufferStatusCompleted) { write_err(err_buf, err_cap, "texture upload failed"); return 4; }

    id<MTLBuffer> uboBuf = [dev newBufferWithBytes:ubo length:ubo_len options:MTLResourceStorageModeShared];
    id<MTLBuffer> outBuf = [dev newBufferWithLength:out_words * 4 options:MTLResourceStorageModeShared];
    std::memset([outBuf contents], 0, out_words * 4);
    [ae setBuffer:uboBuf offset:0 atIndex:ubo_id];
    [ae setBuffer:outBuf offset:0 atIndex:out_id];

    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:pso];
    [enc setBuffer:argbuf offset:0 atIndex:0];
    for (id<MTLTexture> t : textures) [enc useResource:t usage:MTLResourceUsageRead];
    [enc useResource:uboBuf usage:MTLResourceUsageRead];
    [enc useResource:outBuf usage:MTLResourceUsageRead | MTLResourceUsageWrite];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
    [enc endEncoding];
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) {
      write_err(err_buf, err_cap, "compute GPU execution failed");
      return 4;
    }
    std::memcpy(out, [outBuf contents], out_words * 4);
    return 0;
  }
}

// Runs a compute kernel `main0(device <words> src [[buffer(0)]], device <words> dst [[buffer(1)]], gid)` on raw 32-bit
// words, for the differential fuzzer: `n_threads` threads in groups of 64 (the kernels declare LocalSize 64), `in_words`
// input words and `out_words` output words (zero-filled, then copied back whole). Exactly one of `metallib` (a translated
// AIR library) or `msl_src` (reference MSL) must be given. `math_mode` picks how the MSL compiles: 0 = default options,
// 1 = MTLMathModeRelaxed (fast functions, NaN and infinities preserved: the translator's own floating-point model),
// 2 = MTLMathModeSafe. The device and queue are created once and shared by every thread.
int ibuilder_air_oracle_run_compute_words(const uint8_t *metallib, size_t len, const char *msl_src, int math_mode,
                                          const uint32_t *input, size_t in_words, uint32_t *out, size_t out_words,
                                          size_t n_threads, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    if ((metallib == nullptr) == (msl_src == nullptr) || !input || !out || in_words == 0 || out_words == 0 ||
        n_threads == 0) {
      write_err(err_buf, err_cap, "run_compute_words: pass exactly one of metallib / msl_src, and non-empty buffers");
      return 1;
    }
    static id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    static id<MTLCommandQueue> queue = [dev newCommandQueueWithMaxCommandBufferCount:256];
    NSError *err = nil;
    id<MTLLibrary> lib = nil;
    if (metallib) {
      dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
      lib = [dev newLibraryWithData:dd error:&err];
    } else {
      MTLCompileOptions *opts = [MTLCompileOptions new];
      if (@available(macOS 15.0, *)) {
        if (math_mode == 1) opts.mathMode = MTLMathModeRelaxed;
        else if (math_mode == 2) opts.mathMode = MTLMathModeSafe;
      } else if (math_mode == 2) {
        opts.fastMathEnabled = NO;
      }
      lib = [dev newLibraryWithSource:@(msl_src) options:opts error:&err];
    }
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "library load/compile failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@"main0"];
    if (!fn) { write_err(err_buf, err_cap, "main0 not found"); return 2; }
    if (fn.functionConstantsDictionary.count > 0) {
      fn = [lib newFunctionWithName:@"main0" constantValues:[MTLFunctionConstantValues new] error:&err];
      if (!fn) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "specialize main0 failed"); return 2; }
    }
    id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
    if (!pso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed"); return 3; }
    const NSUInteger tg = 64;
    if (pso.maxTotalThreadsPerThreadgroup < tg) { write_err(err_buf, err_cap, "PSO allows fewer than 64 threads per group"); return 3; }
    const NSUInteger groups = (n_threads + tg - 1) / tg;
    id<MTLBuffer> inBuf = [dev newBufferWithLength:in_words * 4 options:MTLResourceStorageModeShared];
    id<MTLBuffer> outBuf = [dev newBufferWithLength:out_words * 4 options:MTLResourceStorageModeShared];
    std::memcpy([inBuf contents], input, in_words * 4);
    std::memset([outBuf contents], 0, out_words * 4);
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:pso];
    [enc setBuffer:inBuf offset:0 atIndex:0];
    [enc setBuffer:outBuf offset:0 atIndex:1];
    [enc dispatchThreadgroups:MTLSizeMake(groups, 1, 1) threadsPerThreadgroup:MTLSizeMake(tg, 1, 1)];
    [enc endEncoding];
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) {
      write_err(err_buf, err_cap, "compute GPU execution failed");
      return 4;
    }
    std::memcpy(out, [outBuf contents], out_words * 4);
    return 0;
  }
}

// Runs a translated compute `.metallib` whose `main0` reads one texture at [[texture(0)]] and writes words to
// [[buffer(0)]]: one 64-thread group. The texture is `tex_type` (an MTLTextureType: 1D, 2D, 2DArray, 3D, Cube,
// TextureBuffer) of `pixel_format` (an MTLPixelFormat), width x height x depth_or_layers (6 faces for a cube, which
// `texels` lists face after face), one mip level, holding `texels` (tightly packed rows of `texel_bytes`).
// `read_write` makes the texture shader-writable too (for an `access::read_write` declaration).
int ibuilder_air_oracle_run_compute_texture(const uint8_t *metallib, size_t len, int tex_type, int pixel_format,
                                            int width, int height, int depth_or_layers, int read_write,
                                            const uint8_t *texels, size_t texel_bytes, uint32_t *out, size_t out_words,
                                            char *err_buf, size_t err_cap) {
  @autoreleasepool {
    if (!metallib || !texels || !out || out_words == 0 || width <= 0 || height <= 0 || depth_or_layers <= 0 ||
        texel_bytes == 0) {
      write_err(err_buf, err_cap, "run_compute_texture: invalid arguments");
      return 1;
    }
    static id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    static id<MTLCommandQueue> queue = [dev newCommandQueue];
    NSError *err = nil;
    dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
    id<MTLLibrary> lib = [dev newLibraryWithData:dd error:&err];
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "library load failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@"main0"];
    if (!fn) { write_err(err_buf, err_cap, "main0 not found"); return 2; }
    id<MTLComputePipelineState> pso = [dev newComputePipelineStateWithFunction:fn error:&err];
    if (!pso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed"); return 3; }

    const MTLTextureType type = static_cast<MTLTextureType>(tex_type);
    const MTLPixelFormat fmt = static_cast<MTLPixelFormat>(pixel_format);
    const MTLTextureUsage usage = MTLTextureUsageShaderRead | (read_write ? MTLTextureUsageShaderWrite : 0);
    const NSUInteger row_bytes = static_cast<NSUInteger>(width) * texel_bytes;
    id<MTLTexture> tex = nil;
    id<MTLBuffer> backing = nil;
    if (type == MTLTextureTypeTextureBuffer) {
      if (height != 1 || depth_or_layers != 1) { write_err(err_buf, err_cap, "texture buffer must be width x 1 x 1"); return 1; }
      const NSUInteger align = [dev minimumLinearTextureAlignmentForPixelFormat:fmt];
      const NSUInteger stride = (row_bytes + align - 1) / align * align;
      backing = [dev newBufferWithBytes:texels length:stride options:MTLResourceStorageModeShared];
      MTLTextureDescriptor *td = [MTLTextureDescriptor textureBufferDescriptorWithPixelFormat:fmt width:width
                                                                              resourceOptions:MTLResourceStorageModeShared
                                                                                        usage:usage];
      tex = [backing newTextureWithDescriptor:td offset:0 bytesPerRow:stride];
    } else {
      MTLTextureDescriptor *td = [MTLTextureDescriptor new];
      td.textureType = type;
      td.pixelFormat = fmt;
      td.width = width;
      td.height = height;
      td.depth = (type == MTLTextureType3D) ? depth_or_layers : 1;
      td.arrayLength = (type == MTLTextureType2DArray) ? depth_or_layers : 1;
      td.mipmapLevelCount = 1;
      td.usage = usage;
      td.storageMode = MTLStorageModeShared;
      tex = [dev newTextureWithDescriptor:td];
      if (tex) {
        const size_t slice_bytes = row_bytes * static_cast<size_t>(height);
        if (type == MTLTextureType3D) {
          [tex replaceRegion:MTLRegionMake3D(0, 0, 0, width, height, depth_or_layers) mipmapLevel:0 slice:0
                   withBytes:texels bytesPerRow:row_bytes bytesPerImage:slice_bytes];
        } else {
          const int slices = (type == MTLTextureTypeCube) ? 6 : (type == MTLTextureType2DArray) ? depth_or_layers : 1;
          for (int s = 0; s < slices; ++s) {
            [tex replaceRegion:MTLRegionMake2D(0, 0, width, height) mipmapLevel:0 slice:s
                     withBytes:texels + slice_bytes * static_cast<size_t>(s) bytesPerRow:row_bytes bytesPerImage:slice_bytes];
          }
        }
      }
    }
    if (!tex) { write_err(err_buf, err_cap, "texture creation failed"); return 1; }

    id<MTLBuffer> outBuf = [dev newBufferWithLength:out_words * 4 options:MTLResourceStorageModeShared];
    std::memset([outBuf contents], 0, out_words * 4);
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
    [enc setComputePipelineState:pso];
    [enc setTexture:tex atIndex:0];
    [enc setBuffer:outBuf offset:0 atIndex:0];
    [enc dispatchThreadgroups:MTLSizeMake(1, 1, 1) threadsPerThreadgroup:MTLSizeMake(64, 1, 1)];
    [enc endEncoding];
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) {
      write_err(err_buf, err_cap, "compute GPU execution failed");
      return 4;
    }
    std::memcpy(out, [outBuf contents], out_words * 4);
    return 0;
  }
}

}  // extern "C"

// One buffer of ibuilder_air_oracle_run_tess, bound directly at [[buffer(index)]]: `data` (`len` bytes) uploaded, and
// copied back after the run when `out` is set. `addr_of` >= 0: the GPU address of the buffer at that position of `bufs`
// is first written into this one's first 8 bytes (dm_geometry_capture.dst).
struct OracleTessBufC {
  uint32_t index;
  uint8_t *data;
  size_t len;
  int32_t addr_of;
  uint8_t out;
};

namespace {

// Deterministic pseudo-random words (xorshift32)
struct TessRng {
  uint32_t s;
  uint32_t next() { s ^= s << 13; s ^= s >> 17; s ^= s << 5; return s; }
  float unit() { return static_cast<float>(next() >> 8) * (1.0f / 16777216.0f); }
};

// Fills a function's spvDescriptorSetBuffer0 (`st`, encoded with `ae`) with resources made from `seed`: a 64 KiB
// constant buffer of floats in [-4, 4) for each pointer member, a 4x4(x4) RGBA16Float texture of values in [0, 1) of the
// member's texture type, a linear repeating sampler. The same seed gives the AIR and the MSL function the same contents.
bool tess_fill_argbuf(id<MTLDevice> dev, MTLStructType *st, id<MTLArgumentEncoder> ae, uint32_t seed,
                      std::vector<id<MTLResource>> &keep, std::vector<id<MTLSamplerState>> &smps, char *err_buf,
                      size_t err_cap) {
  for (MTLStructMember *mem in st.members) {
    const NSUInteger idx = mem.argumentIndex;
    // Seeded per argument index: both functions get the same resource at the same index whatever their member order
    TessRng rng{(seed ^ static_cast<uint32_t>(idx * 0x9E3779B9u)) | 1u};
    for (int w = 0; w < 4; ++w) rng.next();
    if (mem.dataType == MTLDataTypePointer) {
      const NSUInteger n = 16384;
      id<MTLBuffer> b = [dev newBufferWithLength:n * 4 options:MTLResourceStorageModeShared];
      auto *f = static_cast<float *>([b contents]);
      for (NSUInteger i = 0; i < n; ++i) f[i] = rng.unit() * 8.0f - 4.0f;
      [ae setBuffer:b offset:0 atIndex:idx];
      keep.push_back(b);
    } else if (mem.dataType == MTLDataTypeTexture) {
      MTLTextureReferenceType *tr = mem.textureReferenceType;
      if (!tr || tr.textureDataType != MTLDataTypeFloat) {
        write_err(err_buf, err_cap, "run_tess: argument texture that is not a float texture");
        return false;
      }
      MTLTextureDescriptor *td = [MTLTextureDescriptor new];
      td.textureType = tr.textureType;
      td.pixelFormat = MTLPixelFormatRGBA16Float;
      td.width = 4;
      td.height = (tr.textureType == MTLTextureType1D || tr.textureType == MTLTextureType1DArray) ? 1 : 4;
      td.depth = tr.textureType == MTLTextureType3D ? 4 : 1;
      td.arrayLength = (tr.textureType == MTLTextureType2DArray || tr.textureType == MTLTextureType1DArray ||
                        tr.textureType == MTLTextureTypeCubeArray) ? 2 : 1;
      td.usage = MTLTextureUsageShaderRead;
      td.storageMode = MTLStorageModeShared;
      id<MTLTexture> t = [dev newTextureWithDescriptor:td];
      if (!t) { write_err(err_buf, err_cap, "run_tess: texture creation failed"); return false; }
      const NSUInteger slices = (tr.textureType == MTLTextureTypeCube ? 6 : tr.textureType == MTLTextureTypeCubeArray ? 12 : td.arrayLength);
      std::vector<uint16_t> px(4 * 4 * 4 * td.depth);
      for (NSUInteger sl = 0; sl < slices; ++sl) {
        for (auto &h : px) {
          __fp16 v = static_cast<__fp16>(rng.unit());
          std::memcpy(&h, &v, 2);
        }
        [t replaceRegion:MTLRegionMake3D(0, 0, 0, td.width, td.height, td.depth) mipmapLevel:0 slice:sl
               withBytes:px.data() bytesPerRow:td.width * 8 bytesPerImage:td.width * td.height * 8];
      }
      [ae setTexture:t atIndex:idx];
      keep.push_back(t);
    } else if (mem.dataType == MTLDataTypeSampler) {
      MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
      sd.minFilter = sd.magFilter = MTLSamplerMinMagFilterLinear;
      sd.sAddressMode = sd.tAddressMode = sd.rAddressMode = MTLSamplerAddressModeRepeat;
      sd.supportArgumentBuffers = YES;
      id<MTLSamplerState> s = [dev newSamplerStateWithDescriptor:sd];
      [ae setSamplerState:s atIndex:idx];
      smps.push_back(s);
    } else {
      write_err(err_buf, err_cap, "run_tess: argument buffer member of an unsupported type");
      return false;
    }
  }
  return true;
}

}  // namespace

extern "C" {

// Runs a tessellation stage as nvn_tess.inc does, from a metallib or from MSL source (exactly one of them; MSL compiles
// with relaxed math and preserved invariance, as the engine's shader chain): `vertex` 0 dispatches kernel `entry` as
// `count` threadgroups of `threads` with `tg_mem` bytes of threadgroup memory at index 0 (the hull); 1 draws vertex
// function `entry` (rasterization off) over `count` vertices, one instance (the domain's capture entry). Every `bufs`
// entry is bound directly; the function's argument buffer 0, if any, is filled by tess_fill_argbuf(`seed`).
int ibuilder_air_oracle_run_tess(const uint8_t *metallib, size_t len, const char *msl_src, const char *entry, int vertex,
                                 OracleTessBufC *bufs, size_t n_bufs, uint32_t count, uint32_t threads, uint32_t tg_mem,
                                 uint32_t seed, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    if ((metallib == nullptr) == (msl_src == nullptr) || !entry) {
      write_err(err_buf, err_cap, "run_tess: pass exactly one of metallib / msl_src, and an entry");
      return 1;
    }
    static id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    if (!dev) { write_err(err_buf, err_cap, "no Metal device"); return 1; }
    static id<MTLCommandQueue> queue = [dev newCommandQueue];
    NSError *err = nil;
    id<MTLLibrary> lib = nil;
    if (metallib) {
      dispatch_data_t dd = dispatch_data_create(metallib, len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
      lib = [dev newLibraryWithData:dd error:&err];
    } else {
      MTLCompileOptions *co = [MTLCompileOptions new];
      co.mathMode = MTLMathModeRelaxed;
      co.preserveInvariance = YES;
      lib = [dev newLibraryWithSource:@(msl_src) options:co error:&err];
    }
    if (!lib) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "library load/compile failed"); return 2; }
    id<MTLFunction> fn = [lib newFunctionWithName:@(entry) constantValues:[MTLFunctionConstantValues new] error:&err];
    if (!fn) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "entry not found"); return 2; }
    MTLStructType *st = nil;
    id<MTLComputePipelineState> cpso = nil;
    id<MTLRenderPipelineState> rpso = nil;
    if (!vertex) {
      MTLComputePipelineReflection *refl = nil;
      cpso = [dev newComputePipelineStateWithFunction:fn options:MTLPipelineOptionBindingInfo | MTLPipelineOptionBufferTypeInfo
                                           reflection:&refl error:&err];
      if (!cpso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "compute PSO failed"); return 3; }
      if (cpso.maxTotalThreadsPerThreadgroup < threads) { write_err(err_buf, err_cap, "run_tess: threadgroup too large"); return 3; }
      for (id<MTLBinding> b in refl.bindings)
        if (b.type == MTLBindingTypeBuffer && b.index == 0) st = ((id<MTLBufferBinding>)b).bufferStructType;
    } else {
      MTLRenderPipelineDescriptor *rpd = [MTLRenderPipelineDescriptor new];
      rpd.vertexFunction = fn;
      rpd.rasterizationEnabled = NO;
      MTLRenderPipelineReflection *refl = nil;
      rpso = [dev newRenderPipelineStateWithDescriptor:rpd options:MTLPipelineOptionBindingInfo | MTLPipelineOptionBufferTypeInfo
                                            reflection:&refl error:&err];
      if (!rpso) { write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "render PSO failed"); return 3; }
      for (id<MTLBinding> b in refl.vertexBindings)
        if (b.type == MTLBindingTypeBuffer && b.index == 0) st = ((id<MTLBufferBinding>)b).bufferStructType;
    }
    std::vector<id<MTLResource>> keep;
    std::vector<id<MTLSamplerState>> smps;
    id<MTLBuffer> argbuf = nil;
    if (st) {
      id<MTLArgumentEncoder> ae = [fn newArgumentEncoderWithBufferIndex:0];
      if (!ae) { write_err(err_buf, err_cap, "no argument encoder for buffer 0"); return 3; }
      argbuf = [dev newBufferWithLength:std::max<NSUInteger>(ae.encodedLength, 16) options:MTLResourceStorageModeShared];
      [ae setArgumentBuffer:argbuf offset:0];
      if (!tess_fill_argbuf(dev, st, ae, seed, keep, smps, err_buf, err_cap)) return 3;
    }
    std::vector<id<MTLBuffer>> mb(n_bufs);
    for (size_t i = 0; i < n_bufs; ++i) {
      mb[i] = [dev newBufferWithLength:std::max<size_t>(bufs[i].len, 16) options:MTLResourceStorageModeShared];
      if (bufs[i].len) std::memcpy([mb[i] contents], bufs[i].data, bufs[i].len);
    }
    for (size_t i = 0; i < n_bufs; ++i) {
      if (bufs[i].addr_of >= 0 && static_cast<size_t>(bufs[i].addr_of) < n_bufs && bufs[i].len >= 8) {
        uint64_t a = mb[bufs[i].addr_of].gpuAddress;
        std::memcpy([mb[i] contents], &a, 8);
      }
    }
    id<MTLCommandBuffer> cb = [queue commandBuffer];
    if (!vertex) {
      id<MTLComputeCommandEncoder> enc = [cb computeCommandEncoder];
      [enc setComputePipelineState:cpso];
      if (argbuf) [enc setBuffer:argbuf offset:0 atIndex:0];
      for (id<MTLResource> r : keep) [enc useResource:r usage:MTLResourceUsageRead];
      for (size_t i = 0; i < n_bufs; ++i) [enc setBuffer:mb[i] offset:0 atIndex:bufs[i].index];
      if (tg_mem) [enc setThreadgroupMemoryLength:(tg_mem + 15) & ~15u atIndex:0];
      [enc dispatchThreadgroups:MTLSizeMake(count, 1, 1) threadsPerThreadgroup:MTLSizeMake(threads, 1, 1)];
      [enc endEncoding];
    } else {
      MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm width:4 height:4 mipmapped:NO];
      td.usage = MTLTextureUsageRenderTarget;
      id<MTLTexture> rt = [dev newTextureWithDescriptor:td];
      MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor renderPassDescriptor];
      rp.colorAttachments[0].texture = rt;
      rp.colorAttachments[0].loadAction = MTLLoadActionClear;
      rp.colorAttachments[0].storeAction = MTLStoreActionDontCare;
      id<MTLRenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rp];
      [enc setRenderPipelineState:rpso];
      if (argbuf) [enc setVertexBuffer:argbuf offset:0 atIndex:0];
      for (id<MTLResource> r : keep) [enc useResource:r usage:MTLResourceUsageRead stages:MTLRenderStageVertex];
      for (size_t i = 0; i < n_bufs; ++i) {
        [enc setVertexBuffer:mb[i] offset:0 atIndex:bufs[i].index];
        [enc useResource:mb[i] usage:MTLResourceUsageRead | MTLResourceUsageWrite stages:MTLRenderStageVertex];
      }
      [enc drawPrimitives:MTLPrimitiveTypePoint vertexStart:0 vertexCount:count instanceCount:1];
      [enc endEncoding];
    }
    [cb commit];
    wait_bounded(cb);
    if (cb.status != MTLCommandBufferStatusCompleted) {
      write_err(err_buf, err_cap, cb.error ? cb.error.localizedDescription.UTF8String : "GPU execution failed");
      return 4;
    }
    for (size_t i = 0; i < n_bufs; ++i)
      if (bufs[i].out && bufs[i].len) std::memcpy(bufs[i].data, [mb[i] contents], bufs[i].len);
    return 0;
  }
}

int ibuilder_air_oracle_mtl4_msaa_waterfall(const uint8_t *ps_lib, size_t ps_len, const char *ps_entry,
                                            uint32_t *out_written, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    if (out_written) *out_written = 0;
#if defined(__MAC_26_0)
    if (@available(macOS 26.0, *)) {
      id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
      if (!dev) {
        write_err(err_buf, err_cap, "no Metal device available");
        return -1;
      }
      NSError *err = nil;
      MTL4CompilerDescriptor *cd = [MTL4CompilerDescriptor new];
      id<MTL4Compiler> comp = [dev newCompilerWithDescriptor:cd error:&err];
      id<MTL4CommandQueue> q = [dev newMTL4CommandQueue];
      if (!comp || !q) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "Metal 4 unavailable");
        return -1;
      }

      NSString *vs_src =
          @"#include <metal_stdlib>\n"
           "using namespace metal;\n"
           "struct VOut { float4 pos [[position]]; float4 v0 [[user(locn0)]] [[flat]]; };\n"
           "vertex VOut vs0(uint vid [[vertex_id]]) {\n"
           "  uint tri = vid / 3u; uint c = vid % 3u;\n"
           "  float gx = float((tri & 3u) * 2u) / 32.0 - 1.0;\n"
           "  float gy = float(((tri >> 2u) & 3u) * 2u) / 32.0 - 1.0;\n"
           "  float s = 2.0 / 32.0;\n"
           "  float2 p = c == 0u ? float2(gx, gy) : c == 1u ? float2(gx + s, gy) : float2(gx, gy + s);\n"
           "  VOut o; o.pos = float4(p, 0.5, 1.0);\n"
           "  o.v0 = float4(as_type<float>((tri & 15u) * 4u), 0.0, 0.0, 0.0);\n"
           "  return o;\n"
           "}\n";
      id<MTLLibrary> vlib = [dev newLibraryWithSource:vs_src options:[MTLCompileOptions new] error:&err];
      if (!vlib) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "vs compile failed");
        return 2;
      }
      dispatch_data_t dd = dispatch_data_create(ps_lib, ps_len, dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{});
      id<MTLLibrary> flib = [dev newLibraryWithData:dd error:&err];
      if (!flib) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "newLibraryWithData failed");
        return 2;
      }

      MTL4LibraryFunctionDescriptor *vfd = [MTL4LibraryFunctionDescriptor new];
      vfd.library = vlib;
      vfd.name = @"vs0";
      MTL4LibraryFunctionDescriptor *fld = [MTL4LibraryFunctionDescriptor new];
      fld.library = flib;
      fld.name = [NSString stringWithUTF8String:ps_entry];
      MTL4SpecializedFunctionDescriptor *sfd = [MTL4SpecializedFunctionDescriptor new];
      sfd.functionDescriptor = fld;
      MTLFunctionConstantValues *cv = [MTLFunctionConstantValues new];
      BOOL mwa3_off = NO;
      [cv setConstantValue:&mwa3_off type:MTLDataTypeBool atIndex:220];
      sfd.constantValues = cv;

      MTL4RenderPipelineDescriptor *d = [MTL4RenderPipelineDescriptor new];
      d.vertexFunctionDescriptor = vfd;
      d.fragmentFunctionDescriptor = sfd;
      d.rasterSampleCount = 4;
      for (int i = 0; i < 8; ++i) {
        MTL4RenderPipelineColorAttachmentDescriptor *a = d.colorAttachments[i];
        a.pixelFormat = MTLPixelFormatUnspecialized;
        a.writeMask = MTLColorWriteMaskUnspecialized;
        a.blendingState = MTL4BlendStateUnspecialized;
        a.sourceRGBBlendFactor = MTLBlendFactorUnspecialized;
        a.destinationRGBBlendFactor = MTLBlendFactorUnspecialized;
        a.sourceAlphaBlendFactor = MTLBlendFactorUnspecialized;
        a.destinationAlphaBlendFactor = MTLBlendFactorUnspecialized;
        a.rgbBlendOperation = MTLBlendOperationUnspecialized;
        a.alphaBlendOperation = MTLBlendOperationUnspecialized;
      }

      id<MTLRenderPipelineState> base_ps = [comp newRenderPipelineStateWithDescriptor:d compilerTaskOptions:nil error:&err];
      if (!base_ps) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "MTL4 unspec PSO failed");
        return 3;
      }
      MTL4RenderPipelineDescriptor *sd =
          (MTL4RenderPipelineDescriptor *)[base_ps newRenderPipelineDescriptorForSpecialization];
      sd.rasterSampleCount = 4;
      sd.alphaToCoverageState = MTL4AlphaToCoverageStateDisabled;
      sd.rasterizationEnabled = YES;
      for (int i = 0; i < 8; ++i) {
        MTL4RenderPipelineColorAttachmentDescriptor *a = sd.colorAttachments[i];
        a.pixelFormat = MTLPixelFormatInvalid;
        a.writeMask = MTLColorWriteMaskNone;
        a.blendingState = MTL4BlendStateDisabled;
      }
      id<MTLRenderPipelineState> ps =
          [comp newRenderPipelineStateBySpecializationWithDescriptor:sd pipeline:base_ps error:&err];
      if (!ps) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "MTL4 specialize PSO failed");
        return 3;
      }

      MTLTextureDescriptor *td = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatDepth32Float
                                                                                    width:64
                                                                                   height:64
                                                                                mipmapped:NO];
      td.textureType = MTLTextureType2DMultisample;
      td.sampleCount = 4;
      td.usage = MTLTextureUsageRenderTarget;
      td.storageMode = MTLStorageModePrivate;
      id<MTLTexture> dtex = [dev newTextureWithDescriptor:td];

      id<MTLBuffer> outbuf = [dev newBufferWithLength:256 options:MTLResourceStorageModeShared];
      std::memset([outbuf contents], 0, 256);
      id<MTLBuffer> argbuf = [dev newBufferWithLength:64 options:MTLResourceStorageModeShared];
      static_cast<uint64_t *>([argbuf contents])[0] = outbuf.gpuAddress;

      id<MTL4CommandAllocator> alloc = [dev newCommandAllocator];
      id<MTL4CommandBuffer> cb = [dev newCommandBuffer];
      [cb beginCommandBufferWithAllocator:alloc];

      MTL4RenderPassDescriptor *rpd = [MTL4RenderPassDescriptor new];
      rpd.renderTargetWidth = 64;
      rpd.renderTargetHeight = 64;
      rpd.defaultRasterSampleCount = 4;
      rpd.depthAttachment.texture = dtex;
      rpd.depthAttachment.loadAction = MTLLoadActionClear;
      rpd.depthAttachment.storeAction = MTLStoreActionDontCare;
      rpd.depthAttachment.clearDepth = 1.0;

      MTL4ArgumentTableDescriptor *atd = [MTL4ArgumentTableDescriptor new];
      atd.maxBufferBindCount = 4;
      id<MTL4ArgumentTable> at = [dev newArgumentTableWithDescriptor:atd error:&err];
      if (!at) {
        write_err(err_buf, err_cap, err ? err.localizedDescription.UTF8String : "MTL4 argument table failed");
        return 3;
      }
      [at setAddress:argbuf.gpuAddress atIndex:0];

      id<MTL4RenderCommandEncoder> enc = [cb renderCommandEncoderWithDescriptor:rpd];
      [enc setRenderPipelineState:ps];
      [enc setArgumentTable:at atStages:MTLRenderStageFragment];
      [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:48];
      [enc endEncoding];
      [cb endCommandBuffer];

      dispatch_semaphore_t done_sem = dispatch_semaphore_create(0);
      __block NSError *cb_err = nil;
      MTL4CommitOptions *co = [MTL4CommitOptions new];
      [co addFeedbackHandler:^(id<MTL4CommitFeedback> fb) {
        cb_err = fb.error;
        dispatch_semaphore_signal(done_sem);
      }];
      id<MTL4CommandBuffer> cbs[1] = {cb};
      [q commit:cbs count:1 options:co];
      if (dispatch_semaphore_wait(done_sem, dispatch_time(DISPATCH_TIME_NOW, 4LL * NSEC_PER_SEC)) != 0) {
        std::fprintf(stderr, "MTL4 GPU run past 4 s: this process ends\n");
        _exit(124);
      }

      const auto *op = static_cast<const uint32_t *>([outbuf contents]);
      uint32_t written = 0;
      for (int i = 0; i < 16; ++i) {
        if (op[i] == 65535u) ++written;
      }
      if (out_written) *out_written = written;
      if (cb_err != nil) {
        write_err(err_buf, err_cap, cb_err.localizedDescription.UTF8String);
        return 4;
      }
      return 0;
    }
#endif
    write_err(err_buf, err_cap, "Metal 4 unavailable on this macOS");
    return -1;
  }
}

}  // extern "C"
