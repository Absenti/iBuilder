#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4x4 mvp;
    int n;
};

struct F
{
    float4 k;
};

struct P
{
    float4 k;
    int i;
};

struct B
{
    int d[1];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(8u, 1u, 1u);

kernel void vk_7a5962dd38669970_5_3b8b91c75627bee5(device B& b [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]])
{
    b.d[gl_GlobalInvocationID.x] = int(uint(b.d[gl_GlobalInvocationID.x]) * uint(65536)) >> 16;
}

