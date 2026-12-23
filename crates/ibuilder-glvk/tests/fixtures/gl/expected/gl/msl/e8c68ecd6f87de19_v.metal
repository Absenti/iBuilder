#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    float4x4 gm_Matrices[5];
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_19 [[id(0)]];
};

struct gl_e8c68ecd6f87de19_v_out
{
    float2 v_vTexcoord [[user(v_vTexcoord)]];
    float4 gl_Position [[position]];
};

struct gl_e8c68ecd6f87de19_v_in
{
    float3 in_Position [[attribute(0)]];
    float2 in_TextureCoord [[attribute(1)]];
};

vertex gl_e8c68ecd6f87de19_v_out gl_e8c68ecd6f87de19_v(gl_e8c68ecd6f87de19_v_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_e8c68ecd6f87de19_v_out out = {};
    out.gl_Position = (*spvDescriptorSet0.dm_gl_resource_19).gm_Matrices[4] * float4(in.in_Position, 1.0);
    out.v_vTexcoord = in.in_TextureCoord;
    out.gl_Position.z = (out.gl_Position.z + out.gl_Position.w) * 0.5;       // Adjust clip-space for Metal
    return out;
}

