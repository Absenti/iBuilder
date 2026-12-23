#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct Light
{
    float4 color;
    uint enabled;
    float unused;
};

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    Light lights[2];
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_47 [[id(0)]];
};

struct gl_69698c3ae853565b_f_out
{
    float4 color [[color(0)]];
};

static inline __attribute__((always_inline))
float4 dm_mix(thread const float4& a, thread const float4& b, thread const float& c)
{
    return mix(a, b, float4(c));
}

static inline __attribute__((always_inline))
float4 dm_mix(thread const float4& a, thread const float4& b, thread const bool& c)
{
    return select(a, b, bool4(c));
}

fragment gl_69698c3ae853565b_f_out gl_69698c3ae853565b_f(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_69698c3ae853565b_f_out out = {};
    float4 param = (*spvDescriptorSet0.dm_gl_resource_47).lights[0].color;
    float4 param_1 = (*spvDescriptorSet0.dm_gl_resource_47).lights[1].color;
    float param_2 = 0.5;
    float4 param_3 = dm_mix(param, param_1, param_2);
    float4 param_4 = float4(1.0);
    bool param_5 = (*spvDescriptorSet0.dm_gl_resource_47).lights[1].enabled != 0u;
    out.color = dm_mix(param_3, param_4, param_5);
    return out;
}

