#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_3b929affdc41f166_out
{
    float4 col [[user(locn0)]];
    float4 gl_Position [[position]];
};

struct vk_3b929affdc41f166_in
{
    float4 b;
    float3 m;
};

struct vk_3b929affdc41f166_patchIn
{
    float4 centre;
};

[[ patch(triangle, 3) ]] vertex vk_3b929affdc41f166_out vk_3b929affdc41f166_te3(texture2d<float> height [[texture(0)]], sampler heightSmplr [[sampler(0)]], float3 gl_TessCoord [[position_in_patch]], uint gl_PrimitiveID [[patch_id]], const device vk_3b929affdc41f166_patchIn* spvPatchIn [[buffer(20)]], const device vk_3b929affdc41f166_in* spvIn [[buffer(22)]])
{
    vk_3b929affdc41f166_out out = {};
    const device vk_3b929affdc41f166_in* gl_in = &spvIn[gl_PrimitiveID * 3];
    const device vk_3b929affdc41f166_patchIn& patchIn = spvPatchIn[gl_PrimitiveID];
    float4 p = ((gl_in[0].b * gl_TessCoord.x) + (gl_in[1].b * gl_TessCoord.y)) + (gl_in[2].b * gl_TessCoord.z);
    int i = int(uint(int(uint(int(gl_PrimitiveID)) * uint(3))) + uint(1));
    out.col = patchIn.centre + float4((gl_in[0].m + gl_in[1].m) + gl_in[2].m, float(i));
    out.gl_Position = p + height.sample(heightSmplr, p.xy, level(0.0));
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

