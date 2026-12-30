#pragma clang diagnostic ignored "-Wunused-variable"

#include <metal_stdlib>
#include <simd/simd.h>
#include <metal_atomic>

using namespace metal;

struct In
{
    uint data[1];
};

constant uint3 gl_WorkGroupSize [[maybe_unused]] = uint3(8u, 8u, 1u);

struct spvDescriptorSetBuffer0
{
    texture2d<ulong, access::read_write> cp_i0_rg32ui [[id(0)]];
    const device In* cp_s0 [[id(1)]];
    texture2d_array<ulong, access::read_write> cp_i1_rg32ui [[id(2)]];
    texture3d<ulong, access::read_write> cp_i2_rg32ui [[id(3)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint gl_LocalInvocationIndex [[thread_index_in_threadgroup]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]])
{
    uint t = gl_LocalInvocationIndex;
    int2 p = int2(gl_GlobalInvocationID.xy) >> int2(1);
    if (all(p < int2(spvDescriptorSet0.cp_i0_rg32ui.get_width(), spvDescriptorSet0.cp_i0_rg32ui.get_height())))
    {
        uint depth = (*spvDescriptorSet0.cp_s0).data[t] & 3u;
        spvDescriptorSet0.cp_i0_rg32ui.atomic_max(uint2(p), ulong4(as_type<ulong>(uint2(t, depth))));
    }
    spvDescriptorSet0.cp_i1_rg32ui.atomic_min(uint3(int3(p, 2)).xy, uint3(int3(p, 2)).z, ulong4(as_type<ulong>(uint2(t * 5u, t & 1u))));
    spvDescriptorSet0.cp_i2_rg32ui.atomic_max(uint3(int3(p, 1)), ulong4(as_type<ulong>(uint2(t, t >> 3u))));
}

