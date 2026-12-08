#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct fp_c2_t
{
    float4 _RESERVED_IDENTIFIER_FIXUP_m0[4096];
};

struct spvDescriptorSetBuffer0
{
    constant fp_c2_t* fp_c2 [[id(0)]];
    array<texture2d<float>, 301> fp_t2d_cb196610_10570000 [[id(1)]];
    array<sampler, 301> fp_t2d_cb196610_10570000Smplr [[id(302)]];
};

struct main0_out
{
    float4 out_color0 [[color(0)]];
};

struct main0_in
{
    float4 in_attr0 [[user(locn0)]];
};

fragment main0_out main0(main0_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    main0_out out = {};
    float2 _43 = float2(in.in_attr0.xy);
    float4 _48;
    _48 = float4(0.0);
    float4 _49;
    for (int _45 = 1; _45 < 4; _45++, _48 = _49)
    {
        int _55 = ((_45 * 8) + 360) >> 2;
        if (as_type<int>((*spvDescriptorSet0.fp_c2)._RESERVED_IDENTIFIER_FIXUP_m0[_55 >> 2][_55 & 3]) != 0)
        {
            int _65 = _45 + 45;
            _49 = _48 + spvDescriptorSet0.fp_t2d_cb196610_10570000[_65].sample(spvDescriptorSet0.fp_t2d_cb196610_10570000Smplr[_65], _43);
        }
        else
        {
            _49 = _48;
        }
    }
    out.out_color0 = _48;
    return out;
}

