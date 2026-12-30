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

struct vk_7a5962dd38669970_0_18014bf73b40a63c_out
{
    float4 col [[user(locn0)]];
    float4 gl_Position [[position]];
};

struct vk_7a5962dd38669970_0_18014bf73b40a63c_in
{
    float4 pos [[attribute(0)]];
};

vertex vk_7a5962dd38669970_0_18014bf73b40a63c_out vk_7a5962dd38669970_0_18014bf73b40a63c(vk_7a5962dd38669970_0_18014bf73b40a63c_in in [[stage_in]], constant U& u [[buffer(0)]], uint gl_InstanceIndex [[instance_id]])
{
    vk_7a5962dd38669970_0_18014bf73b40a63c_out out = {};
    out.col = in.pos * float(int(uint(u.n) + uint(int(gl_InstanceIndex))));
    out.gl_Position = u.mvp * in.pos;
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

