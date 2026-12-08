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

struct cp_c3_t
{
    float4 _RESERVED_IDENTIFIER_FIXUP_m0[64];
};

struct cp_s0_t
{
    uint _data[1];
};

struct spvDescriptorSetBuffer0
{
    constant cp_c3_t* cp_c3 [[id(0)]];
    device cp_s0_t* cp_s0 [[id(1)]];
    array<texture2d_array<float>, 301> cp_t2da_cb2_0 [[id(2)]];
    array<sampler, 301> cp_t2da_cb2_0Smplr [[id(303)]];
    array<texture2d_array<float>, 301> cp_t2das_cb2_0 [[id(604)]];
    array<sampler, 301> cp_t2das_cb2_0Smplr [[id(905)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]])
{
    int _59 = (as_type<int>((*spvDescriptorSet0.cp_c3)._RESERVED_IDENTIFIER_FIXUP_m0[gl_GlobalInvocationID.x].x) + 128) >> 3;
    float3 _62 = float3(0.5, 0.5, (*spvDescriptorSet0.cp_c3)._RESERVED_IDENTIFIER_FIXUP_m0[gl_GlobalInvocationID.x].y);
    uint4 _65 = as_type<uint4>(spvDescriptorSet0.cp_t2da_cb2_0[_59].sample(spvDescriptorSet0.cp_t2da_cb2_0Smplr[_59], _62.xy, uint(rint(_62.z)), level(0.0)));
    uint _67 = gl_GlobalInvocationID.x * 5u;
    (*spvDescriptorSet0.cp_s0)._data[_67] = _65.x;
    (*spvDescriptorSet0.cp_s0)._data[_67 + 1u] = _65.y;
    (*spvDescriptorSet0.cp_s0)._data[_67 + 2u] = _65.z;
    (*spvDescriptorSet0.cp_s0)._data[_67 + 3u] = _65.w;
    (*spvDescriptorSet0.cp_s0)._data[_67 + 4u] = as_type<uint>(spvDepthCast(spvDescriptorSet0.cp_t2das_cb2_0[_59]).sample_compare(spvDescriptorSet0.cp_t2das_cb2_0Smplr[_59], _62.xy, uint(rint(_62.z)), (*spvDescriptorSet0.cp_c3)._RESERVED_IDENTIFIER_FIXUP_m0[gl_GlobalInvocationID.x].z, level(0.0)));
}

