#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_32d4c107652647a5_out
{
    float4 o [[color(0)]];
};

fragment vk_32d4c107652647a5_out vk_32d4c107652647a5()
{
    vk_32d4c107652647a5_out out = {};
    out.o = float4(7.0);
    return out;
}

