#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct gl_673c8f12beec1325_f_out
{
    float4 gm_FragColor [[color(0)]];
};

struct gl_673c8f12beec1325_f_in
{
    float2 uv [[user(uv)]];
};

static inline __attribute__((always_inline))
float dm_bias(thread const float& t, thread const float& b)
{
    return t / ((((1.0 / b) - 2.0) * (1.0 - t)) + 1.0);
}

static inline __attribute__((always_inline))
float dm_trunc(thread const float& x)
{
    float _21;
    if (x < 0.0)
    {
        _21 = -floor(abs(x));
    }
    else
    {
        _21 = floor(x);
    }
    return _21;
}

fragment gl_673c8f12beec1325_f_out gl_673c8f12beec1325_f(gl_673c8f12beec1325_f_in in [[stage_in]])
{
    gl_673c8f12beec1325_f_out out = {};
    float param = fract(in.uv.x);
    float param_1 = 0.5;
    float param_2 = in.uv.y;
    float v = dm_bias(param, param_1) + dm_trunc(param_2);
    out.gm_FragColor = float4(v);
    return out;
}

