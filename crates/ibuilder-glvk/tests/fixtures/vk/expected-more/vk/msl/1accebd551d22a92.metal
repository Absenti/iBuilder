#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct U
{
    float4 v;
};

struct vk_1accebd551d22a92_out
{
    float4 a [[user(locn0)]];
    float4 gl_Position [[position]];
};

struct vk_1accebd551d22a92_in
{
    float4 pos [[attribute(0)]];
};

vertex vk_1accebd551d22a92_out vk_1accebd551d22a92(vk_1accebd551d22a92_in in [[stage_in]], constant U* u_0 [[buffer(0)]], constant U* u_1 [[buffer(1)]], constant U* u_2 [[buffer(2)]], constant U* u_3 [[buffer(3)]], constant U* u_4 [[buffer(4)]], constant U* u_5 [[buffer(5)]], constant U* u_6 [[buffer(6)]], constant U* u_7 [[buffer(7)]], constant U* u_8 [[buffer(8)]], constant U* u_9 [[buffer(9)]], constant U* u_10 [[buffer(10)]], constant U* u_11 [[buffer(11)]], constant U* u_12 [[buffer(12)]], constant U* u_13 [[buffer(13)]], constant U* u_14 [[buffer(14)]], constant U* u_15 [[buffer(15)]], constant U* u_16 [[buffer(16)]], constant U* u_17 [[buffer(17)]], constant U* u_18 [[buffer(18)]], constant U* u_19 [[buffer(19)]], constant U* u_20 [[buffer(20)]])
{
    constant U* u[] =
    {
        u_0,
        u_1,
        u_2,
        u_3,
        u_4,
        u_5,
        u_6,
        u_7,
        u_8,
        u_9,
        u_10,
        u_11,
        u_12,
        u_13,
        u_14,
        u_15,
        u_16,
        u_17,
        u_18,
        u_19,
        u_20,
    };

    vk_1accebd551d22a92_out out = {};
    out.a = (in.pos + u[20]->v) + u[0]->v;
    out.gl_Position.y = -(out.gl_Position.y);    // Invert Y-axis for Metal
    return out;
}

