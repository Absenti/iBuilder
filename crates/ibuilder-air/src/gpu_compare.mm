// The GPU oracle for any shader: the translated `.metallib` and its reference MSL run on this Mac with the same resources, made from a seed by the reference's
// reflection, and every byte they write is compared (render targets, depth, writable buffers and textures). `oracle_compare` (lib.rs) is its Rust side.
// Only for shaders whose loops end whatever they read: the seeds fill their buffers.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include "gpu_wait.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <map>
#include <string>
#include <vector>

struct OracleCompareOutC {
  uint32_t runs;        // seeds both versions ran with
  uint64_t written;     // 32-bit words the reference changed in its writable buffers and textures, over the runs
  uint64_t kept;        // pixels of the first render target the reference wrote ...
  uint64_t discarded;   // ... and left at the clear colour although a triangle covers the whole target
  uint64_t differing;   // words that differ between the two versions
  double worst;         // the largest relative difference of two floats (an integer or a kept / discarded pixel that differs: infinity)
};

namespace {

constexpr NSUInteger kSide = 64;          // render target
constexpr NSUInteger kBufferBytes = 1 << 18;
constexpr float kClear = 777.0f;

struct Rng {
  uint32_t s;
  Rng(uint32_t seed, uint32_t k) : s((seed * 0x9E3779B9u ^ (k + 1) * 0x85EBCA6Bu) | 1u) { for (int i = 0; i < 6; ++i) next(); }
  uint32_t next() { s ^= s << 13; s ^= s >> 17; s ^= s << 5; return s; }
  float unit() { return static_cast<float>(next() >> 8) * (1.0f / 16777216.0f); }
};

struct Failure { std::string what; };
[[noreturn]] void fail(const std::string &what, NSError *e = nil) {
  throw Failure{e ? what + ": " + e.localizedDescription.UTF8String : what};
}

struct Written {
  std::string name;
  id<MTLResource> res;
  std::vector<uint8_t> before;
};

struct Resources {
  std::vector<id<MTLResource>> all;
  std::vector<Written> rw;
};

struct Color {
  std::string type;
  NSUInteger index;
};

struct Program {
  id<MTLFunction> fn;
  id<MTLRenderPipelineState> render;
  id<MTLComputePipelineState> compute;
  NSArray<id<MTLBinding>> *bindings;
};

struct Output {
  std::string name;
  std::vector<uint8_t> bytes;
  bool floats = false;
};

bool is_uint(MTLDataType t) { return t == MTLDataTypeUInt; }
bool is_int(MTLDataType t) { return t == MTLDataTypeInt; }

size_t texel_bytes(MTLPixelFormat f) {
  switch (f) {
    case MTLPixelFormatR32Uint: case MTLPixelFormatR32Sint: case MTLPixelFormatR32Float: case MTLPixelFormatDepth32Float: return 4;
    case MTLPixelFormatRG32Uint: return 8;
    default: return 16;
  }
}

std::vector<uint8_t> read_texture(id<MTLTexture> t) {
  const size_t bpp = texel_bytes(t.pixelFormat), slice = t.width * t.height * t.depth * bpp;
  std::vector<uint8_t> v(slice * t.arrayLength);
  for (NSUInteger s = 0; s < t.arrayLength; ++s)
    [t getBytes:v.data() + s * slice bytesPerRow:t.width * bpp bytesPerImage:t.width * t.height * bpp
        fromRegion:MTLRegionMake3D(0, 0, 0, t.width, t.height, t.depth) mipmapLevel:0 slice:s];
  return v;
}

std::vector<uint8_t> read_resource(id<MTLResource> r) {
  if ([r conformsToProtocol:@protocol(MTLTexture)]) return read_texture((id<MTLTexture>)r);
  id<MTLBuffer> b = (id<MTLBuffer>)r;
  const auto *p = static_cast<const uint8_t *>(b.contents);
  return {p, p + b.length};
}

id<MTLTexture> make_texture(id<MTLDevice> dev, MTLTextureReferenceType *t, Rng rng) {
  const bool writable = t.access != MTLBindingAccessReadOnly, wide = t.textureDataType == MTLDataTypeULong;
  const bool whole = wide || is_uint(t.textureDataType) || is_int(t.textureDataType);
  MTLTextureDescriptor *d = [MTLTextureDescriptor new];
  d.textureType = t.textureType;
  d.pixelFormat = t.isDepthTexture ? MTLPixelFormatDepth32Float
                  : wide ? MTLPixelFormatRG32Uint
                  : !whole ? MTLPixelFormatRGBA32Float
                  : is_int(t.textureDataType) ? (writable ? MTLPixelFormatR32Sint : MTLPixelFormatRGBA32Sint)
                                              : (writable ? MTLPixelFormatR32Uint : MTLPixelFormatRGBA32Uint);
  const bool flat = t.textureType == MTLTextureType1D, deep = t.textureType == MTLTextureType3D, cube = t.textureType == MTLTextureTypeCube;
  if (!flat && !deep && !cube && t.textureType != MTLTextureType2D && t.textureType != MTLTextureType2DArray) fail("a texture type the oracle does not make");
  d.width = 16;
  d.height = flat ? 1 : 16;
  d.depth = deep ? 16 : 1;
  d.arrayLength = t.textureType == MTLTextureType2DArray ? 4 : 1;
  d.mipmapLevelCount = writable || flat ? 1 : 4;
  d.usage = MTLTextureUsageShaderRead | (writable ? MTLTextureUsageShaderWrite : 0) | (writable && whole ? MTLTextureUsageShaderAtomic : 0);
  d.storageMode = MTLStorageModeShared;
  id<MTLTexture> tex = [dev newTextureWithDescriptor:d];
  if (!tex) fail("texture creation failed");
  const size_t bpp = texel_bytes(d.pixelFormat);
  for (NSUInteger l = 0; l < d.mipmapLevelCount; ++l) {
    const NSUInteger w = 16 >> l, h = std::max<NSUInteger>(d.height >> l, 1), z = std::max<NSUInteger>(d.depth >> l, 1);
    std::vector<uint32_t> px(w * h * z * bpp / 4);
    for (NSUInteger s = 0; s < d.arrayLength * (cube ? 6 : 1); ++s) {
      for (auto &x : px) {
        const float f = rng.unit();
        if (whole) x = rng.next() & 1023; else std::memcpy(&x, &f, 4);
      }
      [tex replaceRegion:MTLRegionMake3D(0, 0, 0, w, h, z) mipmapLevel:l slice:s withBytes:px.data() bytesPerRow:w * bpp bytesPerImage:w * h * bpp];
    }
  }
  return tex;
}

// The members of argument buffer 0 at their [[id]]s: buffers of floats (some runs also hold small integers, which loops and indices need), textures, samplers
void encode(id<MTLDevice> dev, MTLStructType *st, id<MTLArgumentEncoder> ae, uint32_t seed, Resources &out) {
  static NSMutableArray *samplers = [NSMutableArray new];
  for (MTLStructMember *m in st.members) {
    MTLArrayType *at = m.dataType == MTLDataTypeArray ? m.arrayType : nil;
    const MTLDataType type = at ? at.elementType : m.dataType;
    for (NSUInteger i = 0; i < (at ? at.arrayLength : 1); ++i) {
      const NSUInteger idx = m.argumentIndex + i * (at ? at.argumentIndexStride : 1);
      Rng rng(seed, static_cast<uint32_t>(idx));
      if (type == MTLDataTypePointer) {
        id<MTLBuffer> b = [dev newBufferWithLength:kBufferBytes options:MTLResourceStorageModeShared];
        auto *w = static_cast<uint32_t *>(b.contents);
        for (NSUInteger k = 0; k < kBufferBytes / 4; ++k) {
          const float f = seed & 1 ? rng.unit() * 4 - 2 : rng.unit();
          if (seed % 3 == 2 && rng.next() % 4 == 0) w[k] = rng.next() & 7; else std::memcpy(&w[k], &f, 4);
        }
        [ae setBuffer:b offset:0 atIndex:idx];
        out.all.push_back(b);
        if ((at ? at.elementPointerType : m.pointerType).access != MTLBindingAccessReadOnly) out.rw.push_back({m.name.UTF8String, b, read_resource(b)});
      } else if (type == MTLDataTypeTexture) {
        MTLTextureReferenceType *t = at ? at.elementTextureReferenceType : m.textureReferenceType;
        id<MTLTexture> x = make_texture(dev, t, rng);
        [ae setTexture:x atIndex:idx];
        out.all.push_back(x);
        if (t.access != MTLBindingAccessReadOnly) out.rw.push_back({m.name.UTF8String, x, read_resource(x)});
      } else if (type == MTLDataTypeSampler) {
        MTLSamplerDescriptor *sd = [MTLSamplerDescriptor new];
        sd.minFilter = sd.magFilter = MTLSamplerMinMagFilterLinear;
        sd.mipFilter = MTLSamplerMipFilterLinear;
        sd.sAddressMode = sd.tAddressMode = sd.rAddressMode = MTLSamplerAddressModeRepeat;
        sd.supportArgumentBuffers = YES;
        id<MTLSamplerState> s = [dev newSamplerStateWithDescriptor:sd];
        [samplers addObject:s];
        [ae setSamplerState:s atIndex:idx];
      } else {
        fail("an argument buffer member of an unknown type");
      }
    }
  }
}

// Every member the reference has at an [[id]] is one of the same kind there in the translated function. Run otherwise, a shader takes a buffer's address for a texture:
// what it reads is anything, and a loop on it may never end.
bool same_arguments(MTLStructType *want, MTLStructType *got) {
  auto kind = [](MTLStructMember *m) -> std::string {
    MTLArrayType *at = m.dataType == MTLDataTypeArray ? m.arrayType : nil;
    const MTLDataType type = at ? at.elementType : m.dataType;
    MTLTextureReferenceType *t = type != MTLDataTypeTexture ? nil : at ? at.elementTextureReferenceType : m.textureReferenceType;
    return std::to_string(type) + "x" + std::to_string(at ? at.arrayLength : 1) + (t ? "t" + std::to_string(t.textureType) + "d" + std::to_string(t.textureDataType) : "");
  };
  std::map<NSUInteger, std::string> have;
  for (MTLStructMember *m in got.members) have[m.argumentIndex] = kind(m);
  for (MTLStructMember *m in want.members) {
    auto it = have.find(m.argumentIndex);
    if (it == have.end() || it->second != kind(m)) return false;
  }
  return true;
}

std::string block_of(const std::string &msl, const char *name) {
  const std::string head = std::string("struct ") + name + "\n{";
  const size_t i = msl.find(head);
  return i == std::string::npos ? "" : msl.substr(i + head.size(), msl.find("\n};", i) - i - head.size());
}

// The vertex function of a reference fragment shader: a quad over the whole target, then small triangles, with a value for every varying `main0_in` reads
NSString *vertex_for(const std::string &msl, uint32_t seed, std::vector<Color> &colors) {
  NSString *in = @(block_of(msl, "main0_in").c_str()), *out = @(block_of(msl, "main0_out").c_str());
  auto each = [](NSString *text, NSString *pattern, void (^fn)(NSArray<NSString *> *)) {
    NSRegularExpression *re = [NSRegularExpression regularExpressionWithPattern:pattern options:NSRegularExpressionAnchorsMatchLines error:nil];
    for (NSTextCheckingResult *m in [re matchesInString:text options:0 range:NSMakeRange(0, text.length)]) {
      NSMutableArray *g = [NSMutableArray new];
      for (NSUInteger k = 1; k < m.numberOfRanges; ++k) [g addObject:[text substringWithRange:[m rangeAtIndex:k]]];
      fn(g);
    }
  };
  NSMutableString *decls = [NSMutableString new], *body = [NSMutableString new];
  each(in, @"^\\s*(\\w+) \\w+ \\[\\[user\\((\\w+)\\)", ^(NSArray<NSString *> *g) {
    [decls appendFormat:@"%@ %@ [[user(%@)]];\n", g[0], g[1], g[1]];
    const char last = [g[0] characterAtIndex:g[0].length - 1];
    NSString *sw = last == '2' ? @".xy" : last == '3' ? @".xyz" : last == '4' ? @"" : @".x";
    if ([g[0] hasPrefix:@"float"]) [body appendFormat:@"o.%@ = noise(v, %luu)%@;\n", g[1], (unsigned long)g[1].hash % 9973, sw];
    else [body appendFormat:@"o.%@ = %@(as_type<uint4>(noise(v, %luu))%@ >> 28u);\n", g[1], g[0], (unsigned long)g[1].hash % 9973, sw];
  });
  __block std::vector<Color> found;
  each(out, @"^\\s*(\\w+) \\w+ \\[\\[color\\((\\d+)\\)", ^(NSArray<NSString *> *g) { found.push_back({g[0].UTF8String, static_cast<NSUInteger>(g[1].intValue)}); });
  colors = found;
  return [NSString stringWithFormat:
      @"#include <metal_stdlib>\nusing namespace metal;\nstruct O { float4 p [[position]];\n%@};\n"
       "static float4 noise(uint v, uint k) { uint4 x = uint4(v * 7919u + k * 104729u + %uu) + uint4(1u, 2u, 3u, 4u) * 2654435761u; x ^= x >> 16u; x *= 0x7feb352du;"
       " x ^= x >> 15u; x *= 0x846ca68bu; x ^= x >> 16u; return float4(x >> 8u) * (1.0f / 16777216.0f) * %s; }\n"
       "vertex O main0(uint v [[vertex_id]]) { O o; float2 c[6] = {float2(-1, -1), float2(1, -1), float2(-1, 1), float2(1, -1), float2(1, 1), float2(-1, 1)};\n"
       "o.p = float4(v < 6u ? c[v] : noise(v, 777u).xy * 2.2f - 1.1f, 0.25f, 1.0f);\n%@return o; }\n",
      decls, seed, seed & 1 ? "4.0f - 2.0f" : "1.0f", body];
}

MTLPixelFormat target_format(const Color &c) {
  return c.type.rfind("uint", 0) == 0 ? MTLPixelFormatRGBA32Uint : c.type.rfind("int", 0) == 0 ? MTLPixelFormatRGBA32Sint : MTLPixelFormatRGBA32Float;
}

Program make_program(id<MTLDevice> dev, id<MTLLibrary> lib, NSString *entry, id<MTLFunction> vs, const std::vector<Color> &colors) {
  Program p{};
  NSError *e = nil;
  // the constants a function cannot do without (the typed entry point's): zero, the plain float output
  MTLFunctionConstantValues *values = [MTLFunctionConstantValues new];
  const uint32_t zero[4] = {};
  for (MTLFunctionConstant *c in [lib newFunctionWithName:entry].functionConstantsDictionary.allValues)
    if (c.required) [values setConstantValue:zero type:c.type atIndex:c.index];
  p.fn = [lib newFunctionWithName:entry constantValues:values error:&e];
  if (!p.fn) fail("function", e);
  const MTLPipelineOption opts = MTLPipelineOptionBindingInfo | MTLPipelineOptionBufferTypeInfo;
  if (p.fn.functionType == MTLFunctionTypeKernel) {
    MTLComputePipelineReflection *r = nil;
    p.compute = [dev newComputePipelineStateWithFunction:p.fn options:opts reflection:&r error:&e];
    p.bindings = r.bindings;
  } else {
    MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
    d.vertexFunction = vs;
    d.fragmentFunction = p.fn;
    for (const auto &c : colors) d.colorAttachments[c.index].pixelFormat = target_format(c);
    d.depthAttachmentPixelFormat = MTLPixelFormatDepth32Float;
    MTLRenderPipelineReflection *r = nil;
    p.render = [dev newRenderPipelineStateWithDescriptor:d options:opts reflection:&r error:&e];
    p.bindings = r.fragmentBindings;
  }
  if (!p.compute && !p.render) fail("pipeline", e);
  return p;
}

// Runs `p` with the resources `ref`'s reflection asks for. `written`: the words it changed in them
std::vector<Output> run(id<MTLDevice> dev, id<MTLCommandQueue> queue, const Program &p, const Program &ref, uint32_t seed, const std::vector<Color> &colors,
                        MTLSize threads, MTLSize groups, uint64_t &written) {
  Resources res;
  id<MTLBuffer> args = nil;
  std::map<NSUInteger, id<MTLBuffer>> direct;
  id<MTLBuffer> abort_word = [dev newBufferWithLength:16 options:MTLResourceStorageModeShared];
  const NSUInteger group_count = groups.width * groups.height * groups.depth;
  for (id<MTLBinding> b in ref.bindings) {
    if (b.type != MTLBindingTypeBuffer) continue;
    if (b.index == 0) {
      id<MTLArgumentEncoder> ae = [ref.fn newArgumentEncoderWithBufferIndex:0], own = [p.fn newArgumentEncoderWithBufferIndex:0];
      if (ae.encodedLength != own.encodedLength) fail("argument buffer 0 is not of the reference's size");
      MTLStructType *mine = nil;
      for (id<MTLBinding> o in p.bindings) if (o.type == MTLBindingTypeBuffer && o.index == 0) mine = ((id<MTLBufferBinding>)o).bufferStructType;
      if (!same_arguments(((id<MTLBufferBinding>)b).bufferStructType, mine)) fail("argument buffer 0 is not laid out as the reference's");
      args = [dev newBufferWithLength:std::max<NSUInteger>(ae.encodedLength, 16) options:MTLResourceStorageModeShared];
      [ae setArgumentBuffer:args offset:0];
      encode(dev, ((id<MTLBufferBinding>)b).bufferStructType, ae, seed, res);
      continue;
    }
    // the engine's own: dm_blend, dm_loop (28), dm_lop (29), dm_alpha, dm_tg (30)
    id<MTLBuffer> x = [dev newBufferWithLength:p.compute && b.index == 30 ? group_count << 17 : 4096 options:MTLResourceStorageModeShared];
    if (p.compute && b.index == 28) {
      const uint64_t a = abort_word.gpuAddress;
      std::memcpy(x.contents, &a, 8);
      *static_cast<uint32_t *>(abort_word.contents) = 1;  // a guarded loop then ends at its first look at the word, 1024 turns
      static_cast<uint32_t *>(x.contents)[2] = UINT32_MAX;
    }
    direct[b.index] = x;
  }
  id<MTLCommandBuffer> cb = [queue commandBuffer];
  std::vector<std::pair<std::string, id<MTLTexture>>> targets;
  if (p.compute) {
    if (p.compute.maxTotalThreadsPerThreadgroup < threads.width * threads.height * threads.depth) fail("the pipeline takes no threadgroup of this size");
    id<MTLComputeCommandEncoder> e = [cb computeCommandEncoder];
    [e setComputePipelineState:p.compute];
    if (args) [e setBuffer:args offset:0 atIndex:0];
    for (const auto &d : direct) [e setBuffer:d.second offset:0 atIndex:d.first];
    for (id<MTLResource> r : res.all) [e useResource:r usage:MTLResourceUsageRead | MTLResourceUsageWrite];
    [e useResource:abort_word usage:MTLResourceUsageRead | MTLResourceUsageWrite];
    [e dispatchThreadgroups:groups threadsPerThreadgroup:threads];
    [e endEncoding];
  } else {
    auto target = [&](const std::string &name, MTLPixelFormat f) {
      MTLTextureDescriptor *d = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:f width:kSide height:kSide mipmapped:NO];
      d.usage = MTLTextureUsageRenderTarget;
      d.storageMode = MTLStorageModeShared;
      id<MTLTexture> t = [dev newTextureWithDescriptor:d];
      targets.push_back({name, t});
      return t;
    };
    MTLRenderPassDescriptor *rp = [MTLRenderPassDescriptor new];
    for (const auto &c : colors) {
      MTLRenderPassColorAttachmentDescriptor *a = rp.colorAttachments[c.index];
      a.texture = target("color" + std::to_string(c.index), target_format(c));
      a.loadAction = MTLLoadActionClear;
      a.storeAction = MTLStoreActionStore;
      a.clearColor = MTLClearColorMake(kClear, kClear, kClear, kClear);
    }
    rp.depthAttachment.texture = target("depth", MTLPixelFormatDepth32Float);
    rp.depthAttachment.loadAction = MTLLoadActionClear;
    rp.depthAttachment.storeAction = MTLStoreActionStore;
    rp.depthAttachment.clearDepth = 0.875;
    id<MTLRenderCommandEncoder> e = [cb renderCommandEncoderWithDescriptor:rp];
    MTLDepthStencilDescriptor *dd = [MTLDepthStencilDescriptor new];
    dd.depthWriteEnabled = YES;
    dd.depthCompareFunction = MTLCompareFunctionAlways;
    [e setDepthStencilState:[dev newDepthStencilStateWithDescriptor:dd]];
    [e setRenderPipelineState:p.render];
    if (args) [e setFragmentBuffer:args offset:0 atIndex:0];
    for (const auto &d : direct) [e setFragmentBuffer:d.second offset:0 atIndex:d.first];
    for (id<MTLResource> r : res.all) [e useResource:r usage:MTLResourceUsageRead | MTLResourceUsageWrite stages:MTLRenderStageFragment];
    [e drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:6 + 3 * 16];
    [e endEncoding];
  }
  [cb commit];
  wait_bounded(cb);
  if (cb.status != MTLCommandBufferStatusCompleted) fail("GPU", cb.error);
  std::vector<Output> out;
  for (const auto &t : targets) out.push_back({t.first, read_texture(t.second), t.second.pixelFormat != MTLPixelFormatRGBA32Uint && t.second.pixelFormat != MTLPixelFormatRGBA32Sint});
  for (const auto &w : res.rw) {
    Output o{w.name, read_resource(w.res)};
    for (size_t k = 0; k + 4 <= o.bytes.size(); k += 4) written += std::memcmp(&o.bytes[k], &w.before[k], 4) != 0;
    if ([w.res conformsToProtocol:@protocol(MTLTexture)]) o.floats = ((id<MTLTexture>)w.res).pixelFormat == MTLPixelFormatRGBA32Float;
    out.push_back(std::move(o));
  }
  if (p.compute && direct.count(28)) {  // the site of the first loop that was ended
    const auto *w = static_cast<const uint8_t *>(direct[28].contents);
    out.push_back({"dm_loop", {w + 8, w + 12}});
  }
  return out;
}

void compare(const std::vector<Output> &want, const std::vector<Output> &got, uint32_t seed, OracleCompareOutC &r, std::string &first) {
  for (size_t i = 0; i < want.size(); ++i) {
    for (size_t k = 0; k + 4 <= want[i].bytes.size(); k += 4) {
      uint32_t a, b;
      std::memcpy(&a, &want[i].bytes[k], 4);
      std::memcpy(&b, &got[i].bytes[k], 4);
      if (a == b) continue;
      ++r.differing;
      double d = HUGE_VAL;
      float x, y;
      std::memcpy(&x, &a, 4);
      std::memcpy(&y, &b, 4);
      if (want[i].floats && (x == kClear) == (y == kClear) && std::isfinite(x) && std::isfinite(y))
        d = std::fabs(double(x) - y) / std::max({1e-6, std::fabs(double(x)), std::fabs(double(y))});
      r.worst = std::max(r.worst, d);
      if (first.empty()) {
        char t[256];
        std::snprintf(t, sizeof t, "seed %u: %s word %zu is %#x (%g), the reference has %#x (%g)", seed, want[i].name.c_str(), k / 4, b, y, a, x);
        first = t;
      }
    }
  }
}

}  // namespace

// Whether this Mac's GPU is of Metal's Apple family `n` or later: 64-bit texture atomics need 9, vertex_value 10
extern "C" int ibuilder_air_oracle_apple_family(uint32_t n) {
  @autoreleasepool {
    id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    return dev && [dev supportsFamily:static_cast<MTLGPUFamily>(MTLGPUFamilyApple1 + n - 1)] ? 1 : 0;
  }
}

// Loads a library and takes each of its functions, without a pipeline (a Mac before Apple10 cannot draw with vertex_value): their names, or what Metal said
extern "C" int ibuilder_air_oracle_library_functions(const uint8_t *metallib, size_t len, char *buf, size_t cap) {
  @autoreleasepool {
    NSError *e = nil;
    id<MTLLibrary> lib = [MTLCreateSystemDefaultDevice() newLibraryWithData:dispatch_data_create(metallib, len, nil, DISPATCH_DATA_DESTRUCTOR_DEFAULT) error:&e];
    for (NSString *n in lib.functionNames)
      if (![lib newFunctionWithName:n]) lib = nil;
    std::snprintf(buf, cap, "%s", lib ? [lib.functionNames componentsJoinedByString:@" "].UTF8String : e ? e.localizedDescription.UTF8String : "a function is refused");
    return lib ? 0 : 1;
  }
}

extern "C" int ibuilder_air_oracle_compare(const uint8_t *metallib, size_t len, const char *msl, const char *entry, uint32_t seeds, const uint32_t *threads,
                                           const uint32_t *groups, OracleCompareOutC *out, char *err_buf, size_t err_cap) {
  @autoreleasepool {
    *out = {};
    static id<MTLDevice> dev = MTLCreateSystemDefaultDevice();
    static id<MTLCommandQueue> queue = [dev newCommandQueue];
    auto say = [&](const std::string &s) { std::snprintf(err_buf, err_cap, "%s", s.c_str()); };
    if (!dev) { say("no Metal device"); return 1; }
    std::string where = "translated library", first;
    try {
      NSError *e = nil;
      id<MTLLibrary> air = [dev newLibraryWithData:dispatch_data_create(metallib, len, nil, DISPATCH_DATA_DESTRUCTOR_DEFAULT) error:&e];
      if (!air) fail("library", e);
      where = "reference";
      MTLCompileOptions *co = [MTLCompileOptions new];  // as nvn_mtl.m compiles a pack's source
      co.languageVersion = MTLLanguageVersion3_2;
      co.mathMode = MTLMathModeRelaxed;
      co.preserveInvariance = YES;
      id<MTLLibrary> ref = [dev newLibraryWithSource:@(msl) options:co error:&e];
      if (!ref) fail("library", e);
      const bool kernel = [ref newFunctionWithName:@(entry)].functionType == MTLFunctionTypeKernel;
      const MTLSize tg = MTLSizeMake(threads[0], threads[1], threads[2]), grid = MTLSizeMake(groups[0], groups[1], groups[2]);
      for (uint32_t seed = 1; seed <= seeds; ++seed) {
        std::vector<Color> colors;
        id<MTLFunction> vs = nil;
        where = "reference";
        if (!kernel) {
          id<MTLLibrary> vl = [dev newLibraryWithSource:vertex_for(msl, seed, colors) options:nil error:&e];
          if (!vl) fail("vertex library", e);
          vs = [vl newFunctionWithName:@"main0"];
        }
        const Program want = make_program(dev, ref, @(entry), vs, colors);
        const auto a = run(dev, queue, want, want, seed, colors, tg, grid, out->written);
        where = "translated library";
        uint64_t unused = 0;
        const auto b = run(dev, queue, make_program(dev, air, @(entry), vs, colors), want, seed, colors, tg, grid, unused);
        compare(a, b, seed, *out, first);
        if (!colors.empty()) {
          const auto *px = reinterpret_cast<const float *>(a[0].bytes.data());
          for (size_t k = 0; k < kSide * kSide; ++k) (px[4 * k] == kClear ? out->discarded : out->kept) += 1;
        }
        ++out->runs;
      }
    } catch (const Failure &f) {
      say(where + ": " + f.what);
      return 2;
    }
    say(first);
    return 0;
  }
}
