#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct spvDescriptorSetBuffer0
{
    texture2d<float> dm_gl_resource_13 [[id(0)]];
    sampler dm_gl_resource_13Smplr [[id(1)]];
    texturecube<float> dm_gl_resource_23 [[id(2)]];
    sampler dm_gl_resource_23Smplr [[id(3)]];
};

struct gl_abf5877d3c15dd7c_f_out
{
    float4 gm_FragColor [[color(0)]];
};

fragment gl_abf5877d3c15dd7c_f_out gl_abf5877d3c15dd7c_f(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_abf5877d3c15dd7c_f_out out = {};
    out.gm_FragColor = spvDescriptorSet0.dm_gl_resource_13.sample(spvDescriptorSet0.dm_gl_resource_13Smplr, float2(0.5), level(1.0)) + spvDescriptorSet0.dm_gl_resource_23.sample(spvDescriptorSet0.dm_gl_resource_23Smplr, float3(1.0), level(2.0));
    return out;
}

