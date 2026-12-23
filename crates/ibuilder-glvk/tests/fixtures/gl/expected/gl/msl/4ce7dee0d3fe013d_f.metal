#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

struct Pair
{
    float a;
    float2 b;
};

struct Uninst
{
    float4x4 mtxPVW;
    float3x3 rm3;
    float4 arr[3];
    uint flag;
    char _m4_pad[8];
    Pair pair;
    Pair pairs[2];
};

struct BlockA
{
    float4x4 shared_m;
    float4x3 m3x4;
};

struct BlockB
{
    float4x4 shared_m;
};

struct Tight
{
    float2x2 m2;
    float3x2 m2x3r;
};

struct spvDescriptorSetBuffer0
{
    constant Uninst* dm_gl_resource_22 [[id(0)]];
    constant BlockA* dm_gl_resource_67 [[id(1)]];
    constant BlockB* dm_gl_resource_76 [[id(2)]];
    constant Tight* dm_gl_resource_84 [[id(3)]];
};

struct gl_4ce7dee0d3fe013d_f_out
{
    float4 color [[color(0)]];
};

fragment gl_4ce7dee0d3fe013d_f_out gl_4ce7dee0d3fe013d_f(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])
{
    gl_4ce7dee0d3fe013d_f_out out = {};
    out.color = (((((((((*spvDescriptorSet0.dm_gl_resource_22).mtxPVW[0] + float4((*spvDescriptorSet0.dm_gl_resource_22).rm3[0][0], (*spvDescriptorSet0.dm_gl_resource_22).rm3[1][0], (*spvDescriptorSet0.dm_gl_resource_22).rm3[2][0], 0.0)) + (*spvDescriptorSet0.dm_gl_resource_22).arr[0]) + float4(float((*spvDescriptorSet0.dm_gl_resource_22).flag != 0u))) + float4((*spvDescriptorSet0.dm_gl_resource_22).pair.a)) + float4((*spvDescriptorSet0.dm_gl_resource_22).pairs[1].a)) + float4((*spvDescriptorSet0.dm_gl_resource_67).shared_m[0][0], (*spvDescriptorSet0.dm_gl_resource_67).shared_m[1][0], (*spvDescriptorSet0.dm_gl_resource_67).shared_m[2][0], (*spvDescriptorSet0.dm_gl_resource_67).shared_m[3][0])) + float4((*spvDescriptorSet0.dm_gl_resource_67).m3x4[0][0], (*spvDescriptorSet0.dm_gl_resource_67).m3x4[1][0], (*spvDescriptorSet0.dm_gl_resource_67).m3x4[2][0], (*spvDescriptorSet0.dm_gl_resource_67).m3x4[3][0])) + (*spvDescriptorSet0.dm_gl_resource_76).shared_m[0]) + float4((*spvDescriptorSet0.dm_gl_resource_84).m2[0], float3((*spvDescriptorSet0.dm_gl_resource_84).m2x3r[0][0], (*spvDescriptorSet0.dm_gl_resource_84).m2x3r[1][0], (*spvDescriptorSet0.dm_gl_resource_84).m2x3r[2][0]).xy);
    return out;
}

