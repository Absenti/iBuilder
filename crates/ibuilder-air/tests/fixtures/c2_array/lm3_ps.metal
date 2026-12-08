#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

template <typename T>
static inline depth2d<T> spvDepthCast(texture2d<T> t)
{
    return reinterpret_cast<thread const depth2d<T> &>(t);
}

template <typename T>
static inline depth2d_array<T> spvDepthCast(texture2d_array<T> t)
{
    return reinterpret_cast<thread const depth2d_array<T> &>(t);
}

template <typename T>
static inline depthcube<T> spvDepthCast(texturecube<T> t)
{
    return reinterpret_cast<thread const depthcube<T> &>(t);
}

template <typename T>
static inline depthcube_array<T> spvDepthCast(texturecube_array<T> t)
{
    return reinterpret_cast<thread const depthcube_array<T> &>(t);
}

struct fp_c2_t
{
    float4 _RESERVED_IDENTIFIER_FIXUP_m0[4096];
};

struct fp_c3_t
{
    float4 _RESERVED_IDENTIFIER_FIXUP_m0[4096];
};

struct spvDescriptorSetBuffer0
{
    constant fp_c2_t* fp_c2 [[id(0)]];
    constant fp_c3_t* fp_c3 [[id(1)]];
    array<texture2d_array<float>, 301> fp_t2das_cb2_0 [[id(2)]];
    array<sampler, 301> fp_t2das_cb2_0Smplr [[id(303)]];
};

struct main0_out
{
    float4 out_color0 [[color(0)]];
};

struct main0_in
{
    float4 in_attr0 [[user(locn0)]];
};

fragment main0_out main0(main0_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    main0_out out = {};
    int _54 = min(((as_type<int>((*spvDescriptorSet0.fp_c3)._RESERVED_IDENTIFIER_FIXUP_m0[0].x) + 128) >> 3), 300);
    float3 _59 = float3(in.in_attr0.xyz);
    out.out_color0 = float4((spvDepthCast(spvDescriptorSet0.fp_t2das_cb2_0[_54]).sample_compare(spvDescriptorSet0.fp_t2das_cb2_0Smplr[_54], _59.xy, uint(rint(_59.z)), in.in_attr0.w, level(0.0), int2(1, 0)) + spvDepthCast(spvDescriptorSet0.fp_t2das_cb2_0[_54]).gather_compare(spvDescriptorSet0.fp_t2das_cb2_0Smplr[_54], _59.xy, uint(rint(_59.z)), in.in_attr0.w).x) + spvDepthCast(spvDescriptorSet0.fp_t2das_cb2_0[3]).sample_compare(spvDescriptorSet0.fp_t2das_cb2_0Smplr[3], _59.xy, uint(rint(_59.z)), in.in_attr0.w), float(int3(spvDescriptorSet0.fp_t2das_cb2_0[_54].get_width(), spvDescriptorSet0.fp_t2das_cb2_0[_54].get_height(), spvDescriptorSet0.fp_t2das_cb2_0[_54].get_array_size()).x) + (*spvDescriptorSet0.fp_c2)._RESERVED_IDENTIFIER_FIXUP_m0[_54].x, 0.0, 1.0);
    return out;
}

