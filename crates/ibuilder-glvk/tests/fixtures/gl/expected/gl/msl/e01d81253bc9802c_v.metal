#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct gl_e01d81253bc9802c_v_out
{
    float4 gl_Position [[position]];
};

struct gl_e01d81253bc9802c_v_in
{
    float4 pos [[attribute(0)]];
};

vertex gl_e01d81253bc9802c_v_out gl_e01d81253bc9802c_v(gl_e01d81253bc9802c_v_in in [[stage_in]])
{
    gl_e01d81253bc9802c_v_out out = {};
    out.gl_Position = in.pos + float4(3.0, 0.0, 0.0, 0.0);
    out.gl_Position.z = (out.gl_Position.z + out.gl_Position.w) * 0.5;       // Adjust clip-space for Metal
    return out;
}

