#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct Camera
{
    float4x4 mvp;
};

struct vk_25d7066d2c1767e5_out
{
    float3 dir [[user(locn0)]];
    float2 uv [[user(locn1)]];
    float4 gl_Position [[position]];
};

struct vk_25d7066d2c1767e5_in
{
    float4 pos [[attribute(0)]];
    float2 st [[attribute(1)]];
};

static inline __attribute__((always_inline))
float4 _14(thread const float4x4& m, thread const float4& v)
{
    return m * v;
}

vertex vk_25d7066d2c1767e5_out vk_25d7066d2c1767e5(vk_25d7066d2c1767e5_in in [[stage_in]], constant Camera& camera [[buffer(0)]])
{
    vk_25d7066d2c1767e5_out out = {};
    out.dir = in.pos.xyz;
    out.uv = in.st;
    float4x4 param = camera.mvp;
    float4 param_1 = in.pos;
    out.gl_Position = _14(param, param_1);
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

