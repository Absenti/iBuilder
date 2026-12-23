#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct vk_0757eff812b6643b_out
{
    float4 o [[color(0)]];
};

struct vk_0757eff812b6643b_in
{
    float2 uv [[user(locn0)]];
};

fragment vk_0757eff812b6643b_out vk_0757eff812b6643b(vk_0757eff812b6643b_in in [[stage_in]], texture2d<float> t [[texture(0)]], texture2d<float> c [[texture(2)]], texture2d<float> last [[texture(3)]], sampler s0 [[sampler(0)]], sampler s1 [[sampler(1)]], sampler cSmplr [[sampler(2)]])
{
    vk_0757eff812b6643b_out out = {};
    out.o = (t.sample(s0, in.uv) + last.sample(s1, in.uv)) + c.sample(cSmplr, in.uv);
    return out;
}

