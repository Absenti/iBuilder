#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4x4 mvp;
    int shift;
};

struct vk_3a27548bec1218de_out
{
    float4 a [[user(locn0)]];
    float3 n [[user(locn1)]];
    float4 gl_Position [[position]];
};

struct vk_3a27548bec1218de_in
{
    float4 pos [[attribute(0)]];
    float3 nrm [[attribute(1)]];
};

vertex vk_3a27548bec1218de_out vk_3a27548bec1218de(vk_3a27548bec1218de_in in [[stage_in]], constant U& u [[buffer(0)]], uint gl_VertexIndex [[vertex_id]])
{
    vk_3a27548bec1218de_out out = {};
    out.a = u.mvp * in.pos;
    out.n = in.nrm * float(int(uint(int(gl_VertexIndex)) + uint(u.shift)));
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

