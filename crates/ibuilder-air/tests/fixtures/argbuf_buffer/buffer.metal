#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct spvDescriptorSetBuffer0
{
    texture_buffer<float> cp_t_cb3_10 [[id(0)]];
    texture2d<float> cp_t_cb3_14 [[id(1)]];
    sampler cp_t_cb3_14Smplr [[id(2)]];
    texture2d<float, access::write> cp_i0 [[id(3)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]])
{
    int _28 = int(gl_GlobalInvocationID.x);
    int2 _30 = int2(_28, int(gl_GlobalInvocationID.y));
    spvDescriptorSet0.cp_i0.write(spvDescriptorSet0.cp_t_cb3_10.read(uint(_28)) + spvDescriptorSet0.cp_t_cb3_14.read(uint2(_30), 0), uint2(_30));
}

