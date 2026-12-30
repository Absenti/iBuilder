#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_8993a277ee1b104b_out
{
    float4 o [[color(0)]];
};

fragment vk_8993a277ee1b104b_out vk_8993a277ee1b104b()
{
    vk_8993a277ee1b104b_out out = {};
    out.o = float4(5.0);
    return out;
}

