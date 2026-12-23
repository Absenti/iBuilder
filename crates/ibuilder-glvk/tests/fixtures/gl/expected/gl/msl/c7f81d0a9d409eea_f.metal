#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;
constant bool _dm_gl_writes_depth [[function_constant(0)]];

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    uint on;
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_18 [[id(0)]];
};

struct gl_c7f81d0a9d409eea_f_out
{
    float4 color [[color(0)]];
    float gl_FragDepth [[depth(any), function_constant(_dm_gl_writes_depth)]];
};

struct gl_c7f81d0a9d409eea_f_in
{
    float2 uv [[user(uv)]];
};

fragment gl_c7f81d0a9d409eea_f_out gl_c7f81d0a9d409eea_f(gl_c7f81d0a9d409eea_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_c7f81d0a9d409eea_f_out out = {};
    out.color = float4(in.uv, 0.0, ((*spvDescriptorSet0.dm_gl_resource_18).on != 0u) ? 1.0 : 0.5);
    out.gl_FragDepth = in.uv.x;
    return out;
}

