#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_ac50d7913150ab88_out
{
    float4 o [[color(0)]];
};

fragment vk_ac50d7913150ab88_out vk_ac50d7913150ab88()
{
    vk_ac50d7913150ab88_out out = {};
    out.o = float4(1.0);
    return out;
}

