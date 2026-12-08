#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct main0_out
{
    float4 m_46 [[color(0)]];
};

fragment main0_out main0(float4 gl_FragCoord [[position]])
{
    main0_out out = {};
    bool _167 = gl_FragCoord.x > 4.0;
    if (!_167)
    {
        discard_fragment();
    }
    if (!_167)
    {
        return out;
    }
    float _240 = gl_FragCoord.y;
    if (gl_FragCoord.z > 0.5)
    {
        _240 = 0.0;
    }
    bool _333 = _240 > 1.0;
    if (_333)
    {
        discard_fragment();
    }
    if (_333)
    {
        return out;
    }
    out.m_46 = float4(_240);
    return out;
}
