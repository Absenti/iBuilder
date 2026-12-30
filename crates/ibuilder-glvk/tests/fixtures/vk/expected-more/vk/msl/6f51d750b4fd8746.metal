#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_6f51d750b4fd8746_out
{
    float4 o [[color(0)]];
};

fragment vk_6f51d750b4fd8746_out vk_6f51d750b4fd8746()
{
    vk_6f51d750b4fd8746_out out = {};
    out.o = float4(2.0);
    return out;
}

