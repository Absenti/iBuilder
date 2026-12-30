#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4 level0;
    int bias0;
};

struct vk_d5e815ada2e6cdbf_out
{
    float4 b;
    float3 m;
};

struct vk_d5e815ada2e6cdbf_patchOut
{
    float4 centre;
};

struct vk_d5e815ada2e6cdbf_in
{
    float4 a;
    float3 n;
};

kernel void vk_d5e815ada2e6cdbf(constant U& u [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]], device vk_d5e815ada2e6cdbf_out* spvOut [[buffer(28)]], constant uint* spvIndirectParams [[buffer(29)]], device vk_d5e815ada2e6cdbf_patchOut* spvPatchOut [[buffer(27)]], device MTLTriangleTessellationFactorsHalf* spvTessLevel [[buffer(26)]], device vk_d5e815ada2e6cdbf_in* spvIn [[buffer(22)]])
{
    device vk_d5e815ada2e6cdbf_out* gl_out = &spvOut[gl_GlobalInvocationID.x - gl_GlobalInvocationID.x % 3];
    device vk_d5e815ada2e6cdbf_patchOut& patchOut = spvPatchOut[gl_GlobalInvocationID.x / 3];
    device vk_d5e815ada2e6cdbf_in* gl_in = &spvIn[min(gl_GlobalInvocationID.x / 3, spvIndirectParams[1] - 1) * spvIndirectParams[0]];
    uint gl_InvocationID = gl_GlobalInvocationID.x % 3;
    uint gl_PrimitiveID = min(gl_GlobalInvocationID.x / 3, spvIndirectParams[1] - 1);
    gl_out[gl_InvocationID].b = gl_in[gl_InvocationID].a;
    gl_out[gl_InvocationID].m = gl_in[gl_InvocationID].n;
    int k = int(uint(gl_InvocationID) + uint(u.bias0));
    patchOut.centre = (((gl_in[0].a + gl_in[1].a) + gl_in[2].a) / float4(3.0)) + float4(float(k));
    spvTessLevel[gl_PrimitiveID].edgeTessellationFactor[0] = half(u.level0.x);
    spvTessLevel[gl_PrimitiveID].edgeTessellationFactor[1] = half(u.level0.y);
    spvTessLevel[gl_PrimitiveID].edgeTessellationFactor[2] = half(u.level0.z);
    spvTessLevel[gl_PrimitiveID].insideTessellationFactor = half(u.level0.w);
}

