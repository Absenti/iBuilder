#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    int2 u_off;
};

struct spvDescriptorSetBuffer0
{
    texture2d<float> dm_gl_resource_43 [[id(0)]];
    sampler dm_gl_resource_43Smplr [[id(1)]];
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_46 [[id(2)]];
    texture2d<float> dm_gl_resource_55 [[id(3)]];
    sampler dm_gl_resource_55Smplr [[id(4)]];
};

struct gl_81bf59c0227e1b16_f_out
{
    float4 o_color [[color(0)]];
};

struct gl_81bf59c0227e1b16_f_in
{
    float4 v_col [[user(v_col)]];
    float v_w [[user(v_w)]];
};

static inline __attribute__((always_inline))
float4 dm_var_textureOffset(texture2d<float> s, sampler sSmplr, thread const float2& p, thread const int2& o)
{
    return s.sample(sSmplr, (p + (float2(o) / float2(int2(s.get_width(), s.get_height())))));
}

fragment gl_81bf59c0227e1b16_f_out gl_81bf59c0227e1b16_f(gl_81bf59c0227e1b16_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_81bf59c0227e1b16_f_out out = {};
    float2 uv = in.v_col.xy;
    float2 param = uv;
    int2 param_1 = (*spvDescriptorSet0.dm_gl_resource_46).u_off;
    float4 a = dm_var_textureOffset(spvDescriptorSet0.dm_gl_resource_43, spvDescriptorSet0.dm_gl_resource_43Smplr, param, param_1);
    float4 b = spvDescriptorSet0.dm_gl_resource_55.sample(spvDescriptorSet0.dm_gl_resource_55Smplr, uv, int2(1, 0));
    out.o_color = precise::min(a, b) * in.v_w;
    return out;
}

