#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct spvDescriptorSetBuffer0
{
    texture2d<float> dm_gl_resource_13 [[id(0)]];
    sampler dm_gl_resource_13Smplr [[id(1)]];
};

struct gl_249efef64ce22965_f_out
{
    float4 gm_FragColor [[color(0)]];
};

struct gl_249efef64ce22965_f_in
{
    float2 v_vTexcoord [[user(v_vTexcoord)]];
};

fragment gl_249efef64ce22965_f_out gl_249efef64ce22965_f(gl_249efef64ce22965_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_249efef64ce22965_f_out out = {};
    float4 gm_sample = spvDescriptorSet0.dm_gl_resource_13.sample(spvDescriptorSet0.dm_gl_resource_13Smplr, in.v_vTexcoord);
    out.gm_FragColor = gm_sample;
    return out;
}

