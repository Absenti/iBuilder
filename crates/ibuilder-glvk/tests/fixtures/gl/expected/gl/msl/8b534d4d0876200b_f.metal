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

struct spvDescriptorSetBuffer0
{
    texture2d<float> dm_gl_resource_13 [[id(0)]];
    sampler dm_gl_resource_13Smplr [[id(1)]];
};

struct gl_8b534d4d0876200b_f_out
{
    float4 gm_FragColor [[color(0)]];
};

struct gl_8b534d4d0876200b_f_in
{
    float4 v_uv [[user(v_uv)]];
};

fragment gl_8b534d4d0876200b_f_out gl_8b534d4d0876200b_f(gl_8b534d4d0876200b_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_8b534d4d0876200b_f_out out = {};
    float4 _17 = in.v_uv;
    float4 _20 = _17;
    _20.z = _17.w;
    float3 _40 = float3(in.v_uv.xy, in.v_uv.z);
    out.gm_FragColor = float4(float3(spvDepthCast(spvDescriptorSet0.dm_gl_resource_13).sample_compare(spvDescriptorSet0.dm_gl_resource_13Smplr, _20.xy / _20.z, _17.z / _20.z)), 1.0) * float4(float3(spvDepthCast(spvDescriptorSet0.dm_gl_resource_13).sample_compare(spvDescriptorSet0.dm_gl_resource_13Smplr, _40.xy, _40.z)), 1.0);
    return out;
}

