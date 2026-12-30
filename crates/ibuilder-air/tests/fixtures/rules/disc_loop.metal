#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;
constant bool dm_border_off [[function_constant(216)]];
constant bool dm_border_live = !is_function_constant_defined(dm_border_off) || !dm_border_off;
#define DM_BORDER_LIVE dm_border_live

struct dm_border_t { uint mask; float4 k[32]; };
static inline __attribute__((always_inline)) float4 dm_bmix(float4 r, float4 w, float4 k) { return r + (w - r) * k; }
static inline __attribute__((always_inline)) float dm_bmix(float r, float w, float4 k) { return r + (w - r) * k.x; }
template<typename V, typename T, typename... A> static inline __attribute__((always_inline)) V dm_bs(V r, constant dm_border_t* b, uint i, T t, sampler w, A... a)
{
    if (DM_BORDER_LIVE && (b->mask >> i & 1u)) r = dm_bmix(r, t.sample(w, a...), b->k[i]);
    return r;
}

struct C
{
    float4 k[8];
};

struct spvDescriptorSetBuffer0
{
    constant C* fp_c1 [[id(0)]];
    texture2d<float> fp_t0 [[id(1)]];
    sampler fp_t0Smplr [[id(2)]];
    sampler fp_t0Smplr_w [[id(3)]];
    constant dm_border_t* dm_border [[id(4)]];
};

struct main0_out
{
    float4 o0 [[color(0)]];
};

struct main0_in
{
    float4 v0 [[user(locn0)]];
};

struct dm_blend_state { uint zero; uint round; };   // see dmsh_rewrite.py blend_zero
static inline __attribute__((always_inline)) float4 dm_bz(float4 c, uint m)
{
    m &= 3u;
    if (!((m == 1u && c.w == 0.0f) || (m == 2u && c.w == 1.0f))) return c;
    return float4(select(c.xyz, float3(0.0f), (as_type<uint3>(c.xyz) & uint3(0x7f800000u)) == uint3(0x7f800000u)), c.w);   // NaN or Inf by its bits: fast math may assume there is none
}
static inline __attribute__((always_inline)) float4 dm_rop(float4 c, uint m)
{
    m &= 7u;
    if (m == 0u) return c;
    if (m == 4u) {   // a 16-bit float target: the float truncated to a half's bits (toward zero), by the float32 exponent e
        uint4 u = as_type<uint4>(c), e = (u >> 23u) & 0xffu, sg = u & 0x80000000u;
        uint4 t = u & ~((uint4(1u) << (126u - clamp(e, 103u, 113u))) - 1u);   // 10 mantissa bits from e = 113 (2^-14, the smallest normal half), one fewer per exponent below
        t = select(t, sg, e < 103u);   // below the half denormal grid (2^-24): a signed zero
        t = select(t, sg | 0x477fe000u, e > 142u);   // past 65504: the largest finite half
        return as_type<float4>(select(t, u, e == 255u));   // NaN and Inf as they are
    }
    float4 s = m == 1u ? float4(255.0f) : (m == 2u ? float4(65535.0f) : float4(1023.0f, 1023.0f, 1023.0f, 3.0f));
    return rint(precise::clamp(c, 0.0f, 1.0f) * s) / s;   // precise: NaN goes to 0, as both store it; the product is float32's, rint rounds it to nearest even
}
constant uint dm_bz_fc [[function_constant(217)]];   // abi.BLEND_ZERO_FC: per-pipeline zero-weight mask, or bit 31 set (abi.BLEND_FC_DYNAMIC) / undefined to read dm_s.zero
constant uint dm_rop_fc [[function_constant(221)]];   // abi.BLEND_ROUND_FC: per-pipeline ROP rounding mask, or bit 31 set (abi.BLEND_FC_DYNAMIC) / undefined to read dm_s.round
static inline __attribute__((always_inline)) void dm_blend0(thread main0_out& dm_o, constant dm_blend_state& dm_s)
{
    uint m = (is_function_constant_defined(dm_bz_fc) && !(dm_bz_fc & 0x80000000u)) ? dm_bz_fc : dm_s.zero;
    uint r = (is_function_constant_defined(dm_rop_fc) && !(dm_rop_fc & 0x80000000u)) ? dm_rop_fc : dm_s.round;
    if ((m | r) == 0u) return;
    dm_o.o0 = dm_rop(dm_bz(dm_o.o0, m >> 0u), r >> 0u);
}

static __attribute__((always_inline)) main0_out dm_body_main0(main0_in in, constant spvDescriptorSetBuffer0& spvDescriptorSet0, float4 gl_FragCoord, constant dm_blend_state& dm_blend)
{
    main0_out out = {};
    bool dm_disc = false;
    bool _8 = all(bool2(fract(gl_FragCoord.y * 0.25) < 0.5, in.v0.x > 0.20000000298023223876953125));
    dm_disc |= (_8);
    if (!simd_all(dm_disc))
    {
    float4 _37 = float4(0.0);
    int _49 = int(in.v0.y * 7.900000095367431640625) & 7;
    int _42 = _49;
    int _50 = 0;
    do
    {
        _37 += (*spvDescriptorSet0.fp_c1).k[_50 & 7];
        _50++;
    } while ((_50 < _42) && (_50 < 8));
    float4 _78 = dm_bs(spvDescriptorSet0.fp_t0.sample(spvDescriptorSet0.fp_t0Smplr, ((_37.xy * 0.125) + in.v0.zw)), spvDescriptorSet0.dm_border, 0u, spvDescriptorSet0.fp_t0, spvDescriptorSet0.fp_t0Smplr_w, ((_37.xy * 0.125) + in.v0.zw));
    bool _93 = _78.x < 0.100000001490116119384765625;
    dm_disc |= (_93);
    float4 _103 = dfdx(_37) + _78;
    if (!dm_disc)
    {
    out.o0 = (_37 * 0.125) + _103;
    dm_blend0(out, dm_blend);
    return out;
    }
    }
    discard_fragment();
    return out;
}
fragment main0_out main0(main0_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], float4 gl_FragCoord [[position]], constant dm_blend_state& dm_blend [[buffer(28)]])
{
    main0_out out = dm_body_main0(in, spvDescriptorSet0, gl_FragCoord, dm_blend);
    return out;
}




struct dm_alpha_state { uint func; float ref; };   // NVN_ALPHA_FUNC_* and the reference (dmsh_alpha.py)
static inline bool dm_alpha_pass(float a, constant dm_alpha_state& s)
{
    switch (s.func)
    {
        case 1u: return false;
        case 2u: return a < s.ref;
        case 3u: return a == s.ref;
        case 4u: return a <= s.ref;
        case 5u: return a > s.ref;
        case 6u: return a != s.ref;
        case 7u: return a >= s.ref;
        default: return true;
    }
}

struct dm_logic_state { uint op; uint pad0, pad1, pad2; uint4 mask[8]; };   // NVN_LOGIC_OP_* and each colour target's channel masks (dmsh_logic.py)
static inline uint4 dm_logic(uint4 s, uint4 d, constant dm_logic_state& l, uint n)
{
    uint4 r;
    switch (l.op)
    {
        case 0u: r = uint4(0u); break;
        case 1u: r = s & d; break;
        case 2u: r = s & ~d; break;
        case 4u: r = ~s & d; break;
        case 5u: r = d; break;
        case 6u: r = s ^ d; break;
        case 7u: r = s | d; break;
        case 8u: r = ~(s | d); break;
        case 9u: r = ~(s ^ d); break;
        case 10u: r = ~d; break;
        case 11u: r = s | ~d; break;
        case 12u: r = ~s; break;
        case 13u: r = ~s | d; break;
        case 14u: r = ~(s & d); break;
        case 15u: r = uint4(~0u); break;
        default: r = s; break;
    }
    return r & l.mask[n];
}
static inline float4 dm_logic_norm(float4 s, float4 d, constant dm_logic_state& l, uint n)
{
    if (all(l.mask[n] == uint4(0u))) return s;   // not a normalized target: the operation does not apply
    float4 scale = float4(l.mask[n]);
    return float4(dm_logic(uint4(floor(saturate(s) * scale + 0.5f)), uint4(floor(saturate(d) * scale + 0.5f)), l, n)) / scale;
}
constant bool dm_ui0 [[function_constant(208)]];
constant bool dm_si0 [[function_constant(224)]];
constant bool dm_uf0 = !dm_ui0 && !dm_si0;
constant bool dm_at [[function_constant(232)]];
constant bool dm_lo [[function_constant(233)]];
constant bool dm_lfb0 [[function_constant(200)]];
constant bool dm_lfb0_dm_uf0 = dm_lfb0 && dm_uf0 && dm_lo;
constant bool dm_lfb0_dm_ui0 = dm_lfb0 && dm_ui0 && dm_lo;

struct main0_out_u
{
    float4 o0 [[color(0), function_constant(dm_uf0)]];
    uint4 o0_ui [[color(0), function_constant(dm_ui0)]];
    int4 o0_si [[color(0), function_constant(dm_si0)]];
};

fragment main0_out_u main0_u(main0_in in [[stage_in]], constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]], float4 gl_FragCoord [[position]], constant dm_blend_state& dm_blend [[buffer(28)]], constant dm_alpha_state& dm_alpha [[buffer(30), function_constant(dm_at)]], float4 dm_fb0_dm_uf0 [[color(0), function_constant(dm_lfb0_dm_uf0)]], uint4 dm_fb0_dm_ui0 [[color(0), function_constant(dm_lfb0_dm_ui0)]], constant dm_logic_state& dm_lop [[buffer(29), function_constant(dm_lo)]])
{
    main0_out out = dm_body_main0(in, spvDescriptorSet0, gl_FragCoord, dm_blend);
    if (dm_at) { if (!dm_alpha_pass(float(out.o0.w), dm_alpha)) discard_fragment(); }
    main0_out_u r = {};
    if (dm_ui0) r.o0_ui = as_type<uint4>(out.o0); else if (dm_si0) r.o0_si = as_type<int4>(out.o0); else r.o0 = out.o0;
    if (dm_lfb0_dm_uf0) r.o0 = float4(dm_logic_norm(float4(r.o0), dm_fb0_dm_uf0, dm_lop, 0u)); if (dm_lfb0_dm_ui0) r.o0_ui = uint4(dm_logic(uint4(r.o0_ui), dm_fb0_dm_ui0, dm_lop, 0u));
    return r;
}
