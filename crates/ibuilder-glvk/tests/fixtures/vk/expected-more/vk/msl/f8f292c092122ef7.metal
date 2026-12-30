#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_f8f292c092122ef7_out
{
    float4 o [[color(0)]];
};

fragment vk_f8f292c092122ef7_out vk_f8f292c092122ef7()
{
    vk_f8f292c092122ef7_out out = {};
    out.o = float4(3.0);
    return out;
}

