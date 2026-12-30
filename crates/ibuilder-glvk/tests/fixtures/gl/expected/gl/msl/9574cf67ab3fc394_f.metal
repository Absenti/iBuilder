#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock
{
    int2 step_;
};

struct spvDescriptorSetBuffer0
{
    constant _RESERVED_IDENTIFIER_FIXUP_gl_DefaultUniformBlock* dm_gl_resource_197 [[id(0)]];
    texture1d<float> dm_gl_resource_206 [[id(1)]];
    sampler dm_gl_resource_206Smplr [[id(2)]];
    texture1d_array<float> dm_gl_resource_217 [[id(3)]];
    sampler dm_gl_resource_217Smplr [[id(4)]];
    texture2d<float> dm_gl_resource_226 [[id(5)]];
    sampler dm_gl_resource_226Smplr [[id(6)]];
};

struct gl_9574cf67ab3fc394_f_out
{
    float4 color [[color(0)]];
};

struct gl_9574cf67ab3fc394_f_in
{
    float4 uv [[user(uv)]];
};

static inline __attribute__((always_inline))
float4 dm_var_textureOffset(texture1d<float> s, sampler sSmplr, thread const float& p, thread const int& o)
{
    return s.sample(sSmplr, (p + (float(o) / float(int(s.get_width())))));
}

static inline __attribute__((always_inline))
float4 dm_var_textureOffset(texture1d_array<float> s, sampler sSmplr, thread const float2& p, thread const int& o)
{
    float2 _190 = float2(p.x + (float(o) / float(int2(s.get_width(), s.get_array_size()).x)), p.y);
    return s.sample(sSmplr, _190.x, uint(rint(_190.y)));
}

static inline __attribute__((always_inline))
float4 dm_var_textureOffset(texture2d<float> s, sampler sSmplr, thread const float2& p, thread const int2& o)
{
    return s.sample(sSmplr, (p + (float2(o) / float2(int2(s.get_width(), s.get_height())))));
}

static inline __attribute__((always_inline))
float4 dm_var_texelFetchOffset(texture2d<float> s, sampler sSmplr, thread const int2& p, thread const int& l, thread const int2& o)
{
    return s.read(uint2(int2(uint2(p) + uint2(o))), l);
}

static inline __attribute__((always_inline))
float4 dm_var_textureProjOffset(texture1d<float> s, sampler sSmplr, thread const float2& p, thread const int& o)
{
    return s.sample(sSmplr, ((p.x / p.y) + (float(o) / float(int(s.get_width())))));
}

static inline __attribute__((always_inline))
float4 dm_var_textureProjLodOffset(texture2d<float> s, sampler sSmplr, thread const float3& p, thread const float& l, thread const int2& o)
{
    return s.sample(sSmplr, ((p.xy / float2(p.z)) + (float2(o) / float2(max(int2(s.get_width(max(int(l), 0)), s.get_height(max(int(l), 0))), int2(1))))), level(l));
}

static inline __attribute__((always_inline))
float4 dm_var_textureProjGradOffset(texture2d<float> s, sampler sSmplr, thread const float4& p, thread const float2& dx, thread const float2& dy, thread const int2& o)
{
    return s.sample(sSmplr, ((p.xy / float2(p.w)) + (float2(o) / float2(int2(s.get_width(), s.get_height())))), gradient2d(dx, dy));
}

fragment gl_9574cf67ab3fc394_f_out gl_9574cf67ab3fc394_f(gl_9574cf67ab3fc394_f_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_9574cf67ab3fc394_f_out out = {};
    int2 o = int2(uint2((*spvDescriptorSet0.dm_gl_resource_197).step_) * uint2(int2(2)));
    float param = in.uv.x;
    int param_1 = o.x;
    float2 param_2 = in.uv.xy;
    int param_3 = o.x;
    float2 param_4 = in.uv.xy;
    int2 param_5 = o;
    int2 param_6 = int2(in.uv.xy);
    int param_7 = 0;
    int2 param_8 = o;
    float2 param_9 = in.uv.xy;
    int param_10 = o.x;
    float3 param_11 = in.uv.xyz;
    float param_12 = 1.0;
    int2 param_13 = o;
    float4 param_14 = in.uv;
    float2 param_15 = float2(0.00999999977648258209228515625);
    float2 param_16 = float2(0.00999999977648258209228515625);
    int2 param_17 = o;
    out.color = (((((dm_var_textureOffset(spvDescriptorSet0.dm_gl_resource_206, spvDescriptorSet0.dm_gl_resource_206Smplr, param, param_1) + dm_var_textureOffset(spvDescriptorSet0.dm_gl_resource_217, spvDescriptorSet0.dm_gl_resource_217Smplr, param_2, param_3)) + dm_var_textureOffset(spvDescriptorSet0.dm_gl_resource_226, spvDescriptorSet0.dm_gl_resource_226Smplr, param_4, param_5)) + dm_var_texelFetchOffset(spvDescriptorSet0.dm_gl_resource_226, spvDescriptorSet0.dm_gl_resource_226Smplr, param_6, param_7, param_8)) + dm_var_textureProjOffset(spvDescriptorSet0.dm_gl_resource_206, spvDescriptorSet0.dm_gl_resource_206Smplr, param_9, param_10)) + dm_var_textureProjLodOffset(spvDescriptorSet0.dm_gl_resource_226, spvDescriptorSet0.dm_gl_resource_226Smplr, param_11, param_12, param_13)) + dm_var_textureProjGradOffset(spvDescriptorSet0.dm_gl_resource_226, spvDescriptorSet0.dm_gl_resource_226Smplr, param_14, param_15, param_16, param_17);
    return out;
}

