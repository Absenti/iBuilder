#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_d3ecd5276b4df6b8_out
{
    float4 m_4 [[color(0)]];
};

struct vk_d3ecd5276b4df6b8_in
{
    float2 m_2 [[user(locn0)]];
    float2 m_3 [[user(locn0_2)]];
};

fragment vk_d3ecd5276b4df6b8_out vk_d3ecd5276b4df6b8(vk_d3ecd5276b4df6b8_in in [[stage_in]])
{
    vk_d3ecd5276b4df6b8_out out = {};
    out.m_4 = float4(in.m_2, in.m_3);
    return out;
}

