#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

template <typename T>
static inline depth2d<T> spvDepthCast(texture2d<T> t)
{
    return reinterpret_cast<thread const depth2d<T> &>(t);
}

template <typename T>
static inline depth2d_array<T> spvDepthCast(texture2d_array<T> t)
{
    return reinterpret_cast<thread const depth2d_array<T> &>(t);
}

template <typename T>
static inline depthcube<T> spvDepthCast(texturecube<T> t)
{
    return reinterpret_cast<thread const depthcube<T> &>(t);
}

template <typename T>
static inline depthcube_array<T> spvDepthCast(texturecube_array<T> t)
{
    return reinterpret_cast<thread const depthcube_array<T> &>(t);
}

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    int2 step_;
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_204 [[id(0)]];
    texture2d<float> dm_gl_resource_213 [[id(1)]];
    sampler dm_gl_resource_213Smplr [[id(2)]];
    texture2d_array<float> dm_gl_resource_234 [[id(3)]];
    sampler dm_gl_resource_234Smplr [[id(4)]];
    texture2d<float> dm_gl_resource_250 [[id(5)]];
    sampler dm_gl_resource_250Smplr [[id(6)]];
    texture2d<float> dm_gl_resource_285 [[id(7)]];
    sampler dm_gl_resource_285Smplr [[id(8)]];
};

struct gl_b133f9488ccc643d_f_out
{
    float4 color [[color(0)]];
};

struct gl_b133f9488ccc643d_f_in
{
    float2 uv [[user(uv)]];
};

static inline __attribute__((always_inline))
float4 dm_var_textureLodOffset(texture2d<float> s, sampler sSmplr, thread const float2& p, thread const float& l, thread const int2& o)
{
    return s.sample(sSmplr, (p + (float2(o) / float2(max(int2(s.get_width(max(int(l), 0)), s.get_height(max(int(l), 0))), int2(1))))), level(l));
}

static inline __attribute__((always_inline))
float4 fxaaOff(texture2d<float> s, sampler sSmplr, thread const float2& p, int2 d)
{
    float2 param = p;
    float param_1 = 0.0;
    int2 param_2 = d;
    return dm_var_textureLodOffset(s, sSmplr, param, param_1, param_2);
}

static inline __attribute__((always_inline))
float4 dm_var_textureOffset(texture2d<float> s, sampler sSmplr, thread const float2& p, thread const int2& o, thread const float& b)
{
    return s.sample(sSmplr, (p + (float2(o) / float2(int2(s.get_width(), s.get_height())))), bias(b));
}

static inline __attribute__((always_inline))
float4 dm_var_texelFetchOffset(texture2d_array<float> s, sampler sSmplr, thread const int3& p, thread const int& l, thread const int2& o)
{
    int3 _167 = int3(uint3(p) + uint3(int3(o, 0)));
    return s.read(uint2(_167.xy), uint(_167.z), l);
}

static inline __attribute__((always_inline))
float4 dm_var_texelFetchOffset(texture2d<float> s, sampler sSmplr, thread const int2& p, thread const int& l, thread const int2& o)
{
    return s.read(uint2(int2(uint2(p) + uint2(o))), l);
}

static inline __attribute__((always_inline))
float4 dm_var_textureProjOffset(texture2d<float> s, sampler sSmplr, thread const float3& p, thread const int2& o)
{
    return s.sample(sSmplr, ((p.xy / float2(p.z)) + (float2(o) / float2(int2(s.get_width(), s.get_height())))));
}

static inline __attribute__((always_inline))
float4 dm_var_textureGradOffset(texture2d<float> s, sampler sSmplr, thread const float2& p, thread const float2& dx, thread const float2& dy, thread const int2& o)
{
    return s.sample(sSmplr, (p + (float2(o) / float2(int2(s.get_width(), s.get_height())))), gradient2d(dx, dy));
}

static inline __attribute__((always_inline))
float dm_var_textureOffset(texture2d<float> s, sampler sSmplr, thread const float3& p, thread const int2& o)
{
    float3 _188 = float3(p.xy + (float2(o) / float2(int2(s.get_width(), s.get_height()))), p.z);
    return spvDepthCast(s).sample_compare(sSmplr, _188.xy, _188.z);
}

fragment gl_b133f9488ccc643d_f_out gl_b133f9488ccc643d_f(gl_b133f9488ccc643d_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_b133f9488ccc643d_f_out out = {};
    int2 o = int2(uint2((*spvDescriptorSet0.dm_gl_resource_204).step_) * uint2(int2(2)));
    float2 param = in.uv;
    float2 param_1 = in.uv;
    int2 param_2 = o;
    float param_3 = 0.5;
    int3 param_4 = int3(int2(in.uv * 64.0), 1);
    int param_5 = 0;
    int2 param_6 = o;
    out.color = ((fxaaOff(spvDescriptorSet0.dm_gl_resource_213, spvDescriptorSet0.dm_gl_resource_213Smplr, param, o) + spvDescriptorSet0.dm_gl_resource_213.sample(spvDescriptorSet0.dm_gl_resource_213Smplr, in.uv, int2(1, -1))) + dm_var_textureOffset(spvDescriptorSet0.dm_gl_resource_213, spvDescriptorSet0.dm_gl_resource_213Smplr, param_1, param_2, param_3)) + dm_var_texelFetchOffset(spvDescriptorSet0.dm_gl_resource_234, spvDescriptorSet0.dm_gl_resource_234Smplr, param_4, param_5, param_6);
    int2 param_7 = int2(in.uv * 8.0);
    int param_8 = 0;
    int2 param_9 = o;
    out.color += spvDescriptorSet0.dm_gl_resource_213.sample(spvDescriptorSet0.dm_gl_resource_213Smplr, (in.uv + dm_var_texelFetchOffset(spvDescriptorSet0.dm_gl_resource_250, spvDescriptorSet0.dm_gl_resource_250Smplr, param_7, param_8, param_9).xy), level(0.0), int2(1, 0));
    float3 param_10 = float3(in.uv, 1.0);
    int2 param_11 = o;
    float2 param_12 = in.uv;
    float2 param_13 = float2(0.00999999977648258209228515625);
    float2 param_14 = float2(0.00999999977648258209228515625);
    int2 param_15 = o;
    float3 param_16 = float3(in.uv, 0.5);
    int2 param_17 = o;
    out.color += ((dm_var_textureProjOffset(spvDescriptorSet0.dm_gl_resource_213, spvDescriptorSet0.dm_gl_resource_213Smplr, param_10, param_11) + dm_var_textureGradOffset(spvDescriptorSet0.dm_gl_resource_213, spvDescriptorSet0.dm_gl_resource_213Smplr, param_12, param_13, param_14, param_15)) + float4(dm_var_textureOffset(spvDescriptorSet0.dm_gl_resource_285, spvDescriptorSet0.dm_gl_resource_285Smplr, param_16, param_17)));
    return out;
}

