#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_586c5c89bb2ff265_out
{
    float4 a [[user(locn0)]];
    float4 gl_Position [[position]];
};

struct vk_586c5c89bb2ff265_in
{
    float4 pos [[attribute(0)]];
};

vertex vk_586c5c89bb2ff265_out vk_586c5c89bb2ff265(vk_586c5c89bb2ff265_in in [[stage_in]])
{
    vk_586c5c89bb2ff265_out out = {};
    out.a = in.pos;
    out.gl_Position = in.pos;
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

