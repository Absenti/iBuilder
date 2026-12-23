#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct gl_6d47fb5642343044_f_out
{
    float4 dm_FragColor [[color(0)]];
};

static inline __attribute__((always_inline))
float4 color()
{
    return float4(0.75, 0.75, 0.25, 0.75);
}

fragment gl_6d47fb5642343044_f_out gl_6d47fb5642343044_f()
{
    gl_6d47fb5642343044_f_out out = {};
    out.dm_FragColor = color();
    return out;
}

