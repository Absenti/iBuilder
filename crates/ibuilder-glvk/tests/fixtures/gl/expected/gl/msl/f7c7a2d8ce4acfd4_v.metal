#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    float4x4 m;
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_48 [[id(0)]];
};

struct gl_f7c7a2d8ce4acfd4_v_out
{
    float4 gl_Position [[position]];
};

struct gl_f7c7a2d8ce4acfd4_v_in
{
    float2 pos [[attribute(0)]];
};

static inline __attribute__((always_inline))
float4x4 dm_transpose(thread const float4x4& x)
{
    return x * 2.0;
}

static inline __attribute__((always_inline))
float2 dm_select(thread const float2& a, thread const float2& b, thread const bool2& mask)
{
    return select(b, a, bool2(mask.x));
}

vertex gl_f7c7a2d8ce4acfd4_v_out gl_f7c7a2d8ce4acfd4_v(gl_f7c7a2d8ce4acfd4_v_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_f7c7a2d8ce4acfd4_v_out out = {};
    float4x4 param = (*spvDescriptorSet0.dm_gl_resource_48).m;
    float2 param_1 = in.pos;
    float2 param_2 = -in.pos;
    bool2 param_3 = in.pos < float2(0.0);
    out.gl_Position = dm_transpose(param) * float4(dm_select(param_1, param_2, param_3), 0.0, 1.0);
    out.gl_Position.z = (out.gl_Position.z + out.gl_Position.w) * 0.5;       // Adjust clip-space for Metal
    return out;
}

