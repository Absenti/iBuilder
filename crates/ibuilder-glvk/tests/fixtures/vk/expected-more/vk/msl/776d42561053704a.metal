#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_776d42561053704a_out
{
    float4 o [[color(0)]];
};

fragment vk_776d42561053704a_out vk_776d42561053704a()
{
    vk_776d42561053704a_out out = {};
    out.o = float4(6.0);
    return out;
}

