#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_7c410d8ee2f05a7b_out
{
    float4 gl_Position [[position]];
};

struct vk_7c410d8ee2f05a7b_in
{
    float4 b;
};

[[ patch(quad, 3) ]] vertex vk_7c410d8ee2f05a7b_out vk_7c410d8ee2f05a7b_te3(float2 gl_TessCoordIn [[position_in_patch]], uint gl_PrimitiveID [[patch_id]], const device vk_7c410d8ee2f05a7b_in* spvIn [[buffer(22)]])
{
    vk_7c410d8ee2f05a7b_out out = {};
    const device vk_7c410d8ee2f05a7b_in* gl_in = &spvIn[gl_PrimitiveID * 3];
    float3 gl_TessCoord = float3(gl_TessCoordIn.x, gl_TessCoordIn.y, 0.0);
    out.gl_Position = mix(mix(gl_in[0].b, gl_in[1].b, float4(gl_TessCoord.x)), mix(gl_in[3].b, gl_in[2].b, float4(gl_TessCoord.x)), float4(gl_TessCoord.y));
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

