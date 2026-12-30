#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4x4 mvp;
    int shift;
};

struct vk_3a27548bec1218de_tv_out
{
    float4 a;
    float3 n;
};

struct vk_3a27548bec1218de_tv_in
{
    float4 pos [[attribute(0)]];
    float3 nrm [[attribute(1)]];
};

kernel void vk_3a27548bec1218de_tv(vk_3a27548bec1218de_tv_in in [[stage_in]], constant U& u [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]], uint3 spvStageInputSize [[grid_size]], uint3 spvDispatchBase [[grid_origin]], device vk_3a27548bec1218de_tv_out* spvOut [[buffer(28)]])
{
    device vk_3a27548bec1218de_tv_out& out = spvOut[gl_GlobalInvocationID.y * spvStageInputSize.x + gl_GlobalInvocationID.x];
    if (any(gl_GlobalInvocationID >= spvStageInputSize))
        return;
    uint gl_VertexIndex = gl_GlobalInvocationID.x + spvDispatchBase.x;
    out.a = u.mvp * in.pos;
    out.n = in.nrm * float(int(uint(int(gl_VertexIndex)) + uint(u.shift)));
}

