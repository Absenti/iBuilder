#pragma clang diagnostic ignored "-Wmissing-prototypes"

#include <metal_stdlib>
#include <simd/simd.h>

using namespace metal;

// Implementation of the GLSL mod() function, which is slightly different than Metal fmod()
template<typename Tx, typename Ty>
inline Tx mod(Tx x, Ty y)
{
    return x - y * floor(x / y);
}

struct C
{
    float4 k[8];
};

struct spvDescriptorSetBuffer0
{
    constant C* fp_c1 [[id(0)]];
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
    float4 _9 = floor(gl_FragCoord * 0.5);
    bool _18 = mod(_9.x + _9.y, 3.0) < 1.0;
    dm_disc |= (_18);
    bool _36 = in.v0.x < ((*spvDescriptorSet0.fp_c1).k[0].y * 0.5);
    dm_disc |= (_36);
    bool _57 = in.v0.y > 0.75;
    if (dm_disc)
    {
        discard_fragment();
        return out;
    }
    out.o0 = float4(in.v0.xyz * (_57 ? 2.0 : 1.0), 1.0);
    dm_blend0(out, dm_blend);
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
