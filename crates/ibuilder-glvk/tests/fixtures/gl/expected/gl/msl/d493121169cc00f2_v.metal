#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    float4 plane;
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_30 [[id(0)]];
};

struct gl_d493121169cc00f2_v_out
{
    float2 uv [[user(uv)]];
    float4 gl_Position [[position]];
    float gl_ClipDistance [[clip_distance]] [1];
    float gl_ClipDistance_0 [[user(clip0)]];
};

struct gl_d493121169cc00f2_v_in
{
    float4 position [[attribute(0)]];
};

vertex gl_d493121169cc00f2_v_out gl_d493121169cc00f2_v(gl_d493121169cc00f2_v_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], constant uint& gl_d493121169cc00f2_v_clip_mask [[buffer(1)]])
{
    gl_d493121169cc00f2_v_out out = {};
    out.gl_Position = in.position;
    out.uv = in.position.xy;
    out.gl_ClipDistance[0] = dot(in.position, (*spvDescriptorSet0.dm_gl_resource_30).plane);
    out.gl_ClipDistance_0 = out.gl_ClipDistance[0];
    out.gl_Position.z = (out.gl_Position.z + out.gl_Position.w) * 0.5;       // Adjust clip-space for Metal
    for (uint i = 0; i < 1; ++i) if (!(gl_d493121169cc00f2_v_clip_mask & (1u << i))) out.gl_ClipDistance[i] = 1.0;
    return out;
}

