#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4x4 mvp;
    int n;
};

struct F
{
    float4 k;
};

struct P
{
    float4 k;
    int i;
};

struct B
{
    int d[1];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(8u, 1u, 1u);

struct vk_6321e315773d066b_4_71d60ea4102fe324_out
{
    float4 o [[color(0)]];
};

struct vk_6321e315773d066b_4_71d60ea4102fe324_in
{
    float4 col [[user(locn0)]];
};

static inline __attribute__((always_inline))
float4 _22(thread const float4& v, texture2d<float> tex, sampler texSmplr, constant F& f)
{
    return tex.sample(texSmplr, v.xy) * f.k;
}

fragment vk_6321e315773d066b_4_71d60ea4102fe324_out vk_6321e315773d066b_4_71d60ea4102fe324(vk_6321e315773d066b_4_71d60ea4102fe324_in in [[stage_in]], constant F& f [[buffer(0)]], texture2d<float> tex [[texture(0)]], sampler texSmplr [[sampler(0)]])
{
    vk_6321e315773d066b_4_71d60ea4102fe324_out out = {};
    float4 param = in.col;
    out.o = _22(param, tex, texSmplr, f);
    return out;
}

