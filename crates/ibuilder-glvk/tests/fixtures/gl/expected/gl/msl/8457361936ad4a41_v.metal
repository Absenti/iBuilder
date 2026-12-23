#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    float4x4 u_proj;
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_26 [[id(0)]];
};

struct gl_8457361936ad4a41_v_out
{
    float4 dm_LegacyColor [[user(dm_LegacyColor)]];
    float4 v_uv [[user(v_uv)]];
    float4 gl_Position [[position]];
};

struct gl_8457361936ad4a41_v_in
{
    float4 a_pos [[attribute(0)]];
};

vertex gl_8457361936ad4a41_v_out gl_8457361936ad4a41_v(gl_8457361936ad4a41_v_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_8457361936ad4a41_v_out out = {};
    out.v_uv = in.a_pos;
    out.dm_LegacyColor = in.a_pos;
    out.gl_Position = (*spvDescriptorSet0.dm_gl_resource_26).u_proj * in.a_pos;
    out.gl_Position.z = (out.gl_Position.z + out.gl_Position.w) * 0.5;       // Adjust clip-space for Metal
    return out;
}

