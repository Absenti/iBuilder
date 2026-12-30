#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_e0ac420cd843d2b8_out
{
    float4 b;
};

struct vk_e0ac420cd843d2b8_in
{
    float4 a;
    float3 n;
};

kernel void vk_e0ac420cd843d2b8(uint3 gl_GlobalInvocationID [[thread_position_in_grid]], device vk_e0ac420cd843d2b8_out* spvOut [[buffer(28)]], constant uint* spvIndirectParams [[buffer(29)]], device MTLQuadTessellationFactorsHalf* spvTessLevel [[buffer(26)]], device vk_e0ac420cd843d2b8_in* spvIn [[buffer(22)]])
{
    device vk_e0ac420cd843d2b8_out* gl_out = &spvOut[gl_GlobalInvocationID.x - gl_GlobalInvocationID.x % 4];
    device vk_e0ac420cd843d2b8_in* gl_in = &spvIn[min(gl_GlobalInvocationID.x / 4, spvIndirectParams[1] - 1) * spvIndirectParams[0]];
    uint gl_InvocationID = gl_GlobalInvocationID.x % 4;
    uint gl_PrimitiveID = min(gl_GlobalInvocationID.x / 4, spvIndirectParams[1] - 1);
    gl_out[gl_InvocationID].b = gl_in[gl_InvocationID].a + float4(gl_in[gl_InvocationID].n, 0.0);
    spvTessLevel[gl_PrimitiveID].edgeTessellationFactor[0] = half(4.0);
    spvTessLevel[gl_PrimitiveID].edgeTessellationFactor[1] = half(4.0);
    spvTessLevel[gl_PrimitiveID].edgeTessellationFactor[2] = half(4.0);
    spvTessLevel[gl_PrimitiveID].edgeTessellationFactor[3] = half(4.0);
    spvTessLevel[gl_PrimitiveID].insideTessellationFactor[0] = half(2.0);
    spvTessLevel[gl_PrimitiveID].insideTessellationFactor[1] = half(2.0);
}

