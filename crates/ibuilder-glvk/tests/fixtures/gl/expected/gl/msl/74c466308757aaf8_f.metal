#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct gl_74c466308757aaf8_f_out
{
    float4 gm_FragColor [[color(0)]];
};

fragment gl_74c466308757aaf8_f_out gl_74c466308757aaf8_f()
{
    gl_74c466308757aaf8_f_out out = {};
    out.gm_FragColor = float4(0.5);
    return out;
}

