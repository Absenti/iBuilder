#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct main0_out
{
    float4 m_46 [[color(0)]];
    float4 m_48 [[color(1)]];
};

struct main0_in
{
    float4 m_37 [[user(locn0)]];
    float4 m_39 [[user(locn19), flat]];
};

fragment main0_out main0(main0_in in [[stage_in]], texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]])
{
    main0_out out = {};
    float _75 = in.m_39.x;
    float4 _84 = t0.sample(s0, in.m_37.xy);
    bool _132 = _84.x < 0.5;
    bool _134 = !_132;
    float _136 = abs(_75);
    bool _138 = _136 < 1.1754943508222875079687365372222e-38;
    float _140 = _138 ? 0.0 : _75;
    bool _142 = _140 > 0.0;
    bool _144 = !_134;
    bool _146 = _142 && _144;
    if (_146)
    {
        discard_fragment();
    }
    float4 _148 = t0.sample(s0, in.m_37.xy + float2(0.1, 0.2));
    float _172 = abs(_75);
    bool _174 = _172 < 1.1754943508222875079687365372222e-38;
    float _176 = _174 ? 0.0 : _75;
    bool _178 = _176 > 0.0;
    if (!_134)
    {
        if (_178)
        {
            out.m_46.x = 0.0;
            out.m_46.y = 0.0;
            out.m_48.x = 0.0;
            return out;
        }
    }
    bool _210 = _148.w < 0.5;
    bool _212 = !_210;
    if (!_212)
    {
        discard_fragment();
    }
    if (!_212)
    {
        return out;
    }
    out.m_46 = _148;
    out.m_48 = _84;
    return out;
}
