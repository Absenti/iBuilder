#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_2a2b35215137b9ee_out
{
    float4 o [[color(0)]];
};

fragment vk_2a2b35215137b9ee_out vk_2a2b35215137b9ee()
{
    vk_2a2b35215137b9ee_out out = {};
    out.o = float4(4.0);
    return out;
}

