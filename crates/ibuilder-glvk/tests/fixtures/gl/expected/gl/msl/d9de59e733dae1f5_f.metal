#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct spvDescriptorSetBuffer0
{
    texture2d<float> dm_gl_resource_13 [[id(0)]];
    sampler dm_gl_resource_13Smplr [[id(1)]];
};

struct gl_d9de59e733dae1f5_f_out
{
    float4 c [[color(0)]];
};

fragment gl_d9de59e733dae1f5_f_out gl_d9de59e733dae1f5_f(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_d9de59e733dae1f5_f_out out = {};
    out.c = spvDescriptorSet0.dm_gl_resource_13.sample(spvDescriptorSet0.dm_gl_resource_13Smplr, float2(0.5));
    return out;
}

