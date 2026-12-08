//
//  quad.metal — single MSL source, compiled twice.
//
//  USE_AB=0 : "classic" bindings, texture at [[texture(0)]] + sampler at [[sampler(0)]].
//  USE_AB=1 : the same sampling math, but the resources come from an argument buffer
//             ([[buffer(0)]]) holding `texture2d<float> t[16]` and `sampler s[2]`,
//             indexed dynamically (requires MTLArgumentBuffersTier2).
//
//  Both variants must produce bit-identical pixels.
//
#include <metal_stdlib>
using namespace metal;

#ifndef USE_AB
#define USE_AB 0
#endif

#define TEX_COUNT 16
#define SMP_COUNT 2

struct VSOut {
    float4 position [[position]];
    float2 uv;
};

// Layout is 2 x float4 so the C side is trivially identical (32 bytes).
struct QuadParams {
    float4 rect;    // origin.xy + size.zw, normalized screen space, y down
    float4 depth;   // .x used, 0..1
};

// Full-screen quad as a 4-vertex triangle strip. uv == corner in [0,1]^2.
vertex VSOut vs_quad(uint vid [[vertex_id]], constant QuadParams &p [[buffer(0)]]) {
    float2 c = float2(float(vid & 1u), float(vid >> 1));
    VSOut o;
    float2 s = p.rect.xy + c * p.rect.zw;
    o.position = float4(s.x * 2.0f - 1.0f, 1.0f - s.y * 2.0f, p.depth.x, 1.0f);
    o.uv = c;
    return o;
}

// Test A: solid color; only the depth buffer varies between the two runs.
fragment float4 fs_solid(VSOut in [[stage_in]], constant float4 &color [[buffer(1)]]) {
    return color;
}

// Test F: one triangle given in clip space (x, y, z, 1), so its edges run at every angle and a 4x MSAA
// target has partially covered pixels the resolve has to average.
struct TriParams { float4 p[3]; };
vertex VSOut vs_tri(uint vid [[vertex_id]], constant TriParams &t [[buffer(0)]]) {
    VSOut o;
    o.position = t.p[vid];
    o.uv = float2(0.0f);
    return o;
}

// Test F_mrt: two colour outputs from the same draw, the second another function of the colour, so the two
// attachments hold different samples
struct Solid2Out { float4 c0 [[color(0)]]; float4 c1 [[color(1)]]; };
fragment Solid2Out fs_solid2(VSOut in [[stage_in]], constant float4 &color [[buffer(1)]]) {
    Solid2Out o;
    o.c0 = color;
    o.c1 = float4(1.0f - color.b, color.r * 0.5f, 1.0f - color.g, 1.0f);
    return o;
}

struct StrideParams {
    uint stripe;      // which texture/sampler slot
    uint count;       // stripe count
    uint samplerIdx;  // 0 = nearest/clamp, 1 = linear/repeat
    uint pad;
};

#if USE_AB
struct ABArgs {
    texture2d<float> t[TEX_COUNT];
    sampler          s[SMP_COUNT];
};

// One draw, dynamic index into the argument-buffer resource arrays.
fragment float4 fs_stripe(VSOut in [[stage_in]],
                          constant ABArgs &ab [[buffer(0)]],
                          constant StrideParams &p [[buffer(1)]])
{
    uint idx = min(uint(in.uv.x * float(p.count)), p.count - 1u);
    float origin = float(idx) / float(p.count);
    float2 luv = float2((in.uv.x - origin) * float(p.count), in.uv.y);
    return ab.t[idx].sample(ab.s[idx & 1u], luv);
}
#else
// Sixteen draws, one texture + one sampler bound per draw.
fragment float4 fs_stripe(VSOut in [[stage_in]],
                          texture2d<float> tex [[texture(0)]],
                          sampler smp [[sampler(0)]],
                          constant StrideParams &p [[buffer(1)]])
{
    float2 luv = float2((in.uv.x - float(p.stripe) / float(p.count)) * float(p.count), in.uv.y);
    return tex.sample(smp, luv);
}
#endif
