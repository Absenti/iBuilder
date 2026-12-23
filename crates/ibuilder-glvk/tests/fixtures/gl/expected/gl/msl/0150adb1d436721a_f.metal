#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct spvDescriptorSetBuffer0
{
    texture2d<float> dm_gl_resource_27 [[id(0)]];
    sampler dm_gl_resource_27Smplr [[id(1)]];
};

struct gl_0150adb1d436721a_f_out
{
    float4 color [[color(0)]];
};

struct gl_0150adb1d436721a_f_in
{
    float2 uv [[user(uv)]];
};

fragment gl_0150adb1d436721a_f_out gl_0150adb1d436721a_f(gl_0150adb1d436721a_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_0150adb1d436721a_f_out out = {};
    if (in.uv.x < 0.0)
    {
        discard_fragment();
    }
    out.color = spvDescriptorSet0.dm_gl_resource_27.sample(spvDescriptorSet0.dm_gl_resource_27Smplr, in.uv);
    return out;
}

