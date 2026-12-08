#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct spvDescriptorSetBuffer0
{
    texture2d<float> cp_t0 [[id(0)]];
    sampler cp_t0Smplr [[id(1)]];
    texture2d<float, access::write> cp_i0 [[id(2)]];
};

kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], uint3 gl_GlobalInvocationID [[thread_position_in_grid]])
{
    int2 _27 = int2(int(gl_GlobalInvocationID.x), int(gl_GlobalInvocationID.y));
    spvDescriptorSet0.cp_i0.write(spvDescriptorSet0.cp_t0.read(uint2(_27), 0), uint2(_27));
}

