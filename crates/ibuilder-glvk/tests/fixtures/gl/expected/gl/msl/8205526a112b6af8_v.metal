#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    float4x3 bones[2];
    float3x4 world;
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_23 [[id(0)]];
};

struct gl_8205526a112b6af8_v_out
{
    float4 gl_Position [[position]];
};

struct gl_8205526a112b6af8_v_in
{
    float4 p [[attribute(0)]];
};

vertex gl_8205526a112b6af8_v_out gl_8205526a112b6af8_v(gl_8205526a112b6af8_v_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_8205526a112b6af8_v_out out = {};
    out.gl_Position = ((*spvDescriptorSet0.dm_gl_resource_23).world * ((*spvDescriptorSet0.dm_gl_resource_23).bones[1] * in.p)) + float4((*spvDescriptorSet0.dm_gl_resource_23).bones[0][0], 0.0);
    out.gl_Position.z = (out.gl_Position.z + out.gl_Position.w) * 0.5;       // Adjust clip-space for Metal
    return out;
}

