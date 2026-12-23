#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    float4 planes[2];
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_28 [[id(0)]];
};

struct gl_bb7c4c74a0a6cd2a_v_out
{
    float4 gl_Position [[position]];
    float gl_ClipDistance [[clip_distance]] [2];
    float gl_ClipDistance_0 [[user(clip0)]];
    float gl_ClipDistance_1 [[user(clip1)]];
};

struct gl_bb7c4c74a0a6cd2a_v_in
{
    float4 position [[attribute(0)]];
};

vertex gl_bb7c4c74a0a6cd2a_v_out gl_bb7c4c74a0a6cd2a_v(gl_bb7c4c74a0a6cd2a_v_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], constant uint& gl_bb7c4c74a0a6cd2a_v_clip_mask [[buffer(1)]])
{
    gl_bb7c4c74a0a6cd2a_v_out out = {};
    out.gl_Position = in.position;
    out.gl_ClipDistance[0] = dot(in.position, (*spvDescriptorSet0.dm_gl_resource_28).planes[0]);
    out.gl_ClipDistance[1] = dot(in.position, (*spvDescriptorSet0.dm_gl_resource_28).planes[1]);
    out.gl_ClipDistance_0 = out.gl_ClipDistance[0];
    out.gl_ClipDistance_1 = out.gl_ClipDistance[1];
    out.gl_Position.z = (out.gl_Position.z + out.gl_Position.w) * 0.5;       // Adjust clip-space for Metal
    for (uint i = 0; i < 2; ++i) if (!(gl_bb7c4c74a0a6cd2a_v_clip_mask & (1u << i))) out.gl_ClipDistance[i] = 1.0;
    return out;
}

