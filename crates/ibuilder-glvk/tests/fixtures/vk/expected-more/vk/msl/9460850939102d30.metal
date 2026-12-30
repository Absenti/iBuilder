#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4 v;
};

struct P
{
    float4 k;
};

struct vk_9460850939102d30_out
{
    float4 a [[user(locn0)]];
    float4 gl_Position [[position]];
};

struct vk_9460850939102d30_in
{
    float4 pos [[attribute(0)]];
};

vertex vk_9460850939102d30_out vk_9460850939102d30(vk_9460850939102d30_in in [[stage_in]], constant U& u [[buffer(0)]], constant P& pc [[buffer(1)]])
{
    vk_9460850939102d30_out out = {};
    out.a = (in.pos + u.v) + pc.k;
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

