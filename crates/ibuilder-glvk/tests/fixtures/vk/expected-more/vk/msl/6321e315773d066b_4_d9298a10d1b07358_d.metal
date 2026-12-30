#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4x4 mvp;
    int n;
};

struct F
{
    float4 k;
};

struct P
{
    float4 k;
    int i;
};

struct B
{
    int d[1];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(8u, 1u, 1u);

struct vk_6321e315773d066b_4_d9298a10d1b07358_d_out
{
    float4 o [[color(0)]];
    float4 o1 [[color(0), index(1)]];
};

struct vk_6321e315773d066b_4_d9298a10d1b07358_d_in
{
    float4 col [[user(locn0)]];
};

fragment vk_6321e315773d066b_4_d9298a10d1b07358_d_out vk_6321e315773d066b_4_d9298a10d1b07358_d(vk_6321e315773d066b_4_d9298a10d1b07358_d_in in [[stage_in]], constant P& pc [[buffer(0)]])
{
    vk_6321e315773d066b_4_d9298a10d1b07358_d_out out = {};
    int j = int(uint(pc.i) * uint(65536));
    out.o = (in.col + pc.k) + float4(float(j >> 16));
    out.o1 = in.col;
    return out;
}

