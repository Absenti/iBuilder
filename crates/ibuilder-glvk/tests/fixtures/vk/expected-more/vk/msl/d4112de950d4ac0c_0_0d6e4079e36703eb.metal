#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_d4112de950d4ac0c_0_0d6e4079e36703eb_out
{
    float4 gl_Position [[position]];
};

vertex vk_d4112de950d4ac0c_0_0d6e4079e36703eb_out vk_d4112de950d4ac0c_0_0d6e4079e36703eb()
{
    vk_d4112de950d4ac0c_0_0d6e4079e36703eb_out out = {};
    out.gl_Position = float4(1.0);
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

