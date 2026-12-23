#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct spvDescriptorSetBuffer0
{
    texture2d<float> dm_gl_resource_21 [[id(0)]];
    sampler dm_gl_resource_21Smplr [[id(1)]];
};

struct gl_95dc7ed74e835caf_f_out
{
    float4 gm_FragColor [[color(0)]];
};

struct gl_95dc7ed74e835caf_f_in
{
    float2 v [[user(v)]];
};

static inline __attribute__((always_inline))
float4 tint(thread const float4& c)
{
    return c;
}

fragment gl_95dc7ed74e835caf_f_out gl_95dc7ed74e835caf_f(gl_95dc7ed74e835caf_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_95dc7ed74e835caf_f_out out = {};
    float4 param = spvDescriptorSet0.dm_gl_resource_21.sample(spvDescriptorSet0.dm_gl_resource_21Smplr, in.v);
    out.gm_FragColor = tint(param);
    return out;
}

