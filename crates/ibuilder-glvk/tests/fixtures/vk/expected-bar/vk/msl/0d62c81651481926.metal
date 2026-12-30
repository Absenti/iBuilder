#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_0d62c81651481926_out
{
    float4 color [[color(0)]];
};

struct vk_0d62c81651481926_in
{
    float3 dir [[user(locn0)]];
    float2 uv [[user(locn1)]];
};

static inline __attribute__((always_inline))
float _11(thread const float3& v)
{
    return dot(v, v);
}

static inline __attribute__((always_inline))
float _16(thread const float& x)
{
    return precise::clamp(x, 0.0, 1.0);
}

fragment vk_0d62c81651481926_out vk_0d62c81651481926(vk_0d62c81651481926_in in [[stage_in]], texture2d<float> albedo [[texture(0)]], sampler albedoSmplr [[sampler(0)]])
{
    vk_0d62c81651481926_out out = {};
    float3 param = in.dir;
    float param_1 = _11(param);
    out.color = albedo.sample(albedoSmplr, in.uv) * _16(param_1);
    return out;
}

