#!/usr/bin/env python3
"""fuzz153.py <out dir> [--seed N] [--n N] [--steps a,b,...] [--chain-res DIR]: fuzz34.py's driver (fuzz.py) with the generators of the idioms nxnative 2b67b381 (NX2Apple v1.5.3) added to
the chain (docs/SHADER-CHAIN-PORT.md, the 34a7b06 -> 2b67b381 section): dmsh_rewrite.discard_outputs (immutable bools, the scope stack, switch labels, comments, goto, unbraced bodies),
dmsh_reflect.pool_early_variant (the main0_early twin: over pool_arrays' output with `arrays`, or over raw text), pool_arrays' row-fetch pools (`_cb0_40000001`: dm_pool_read_1d),
BUFFER-pool texture atomics (dm_buffer_coord) and the spvImageFence skip, fs_uint's depth gating (dm_wd), dmsh_fetch._screen_uv_vars (fold's `tiled` calls), and
pool_fallback / pool_image / pool_row_fetch on `_cb0_40000001` names. The Python is the oracle (stepdiff.py)."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fuzz, fuzz34  # noqa: F401  (fuzz34 registers the 34a7b06 generators this one extends)
from fuzz import rng, ch, maybe, PRELUDE, gen, GENS

# ----------------------------------------------------------------------------------------------------------------------------- discard_outputs
def _out_write():
    rhs = ch('float4(1.0)', '_5', 'float4(_6, 0.0, 0.0, 1.0)', 'as_type<float4>(_7)', 'static_cast<float4>(_8)', 'float4(f(_5))', '_5 = _6', 'float4(_9++)', 'uint4(2u)', 'select(_5, _6, _10)', '_5 == _6 ? _5 : _6')
    return f'out.m_{ch(3, 4, 5)}{ch("", "", "", ".x", ".xy", ".rgb", ".xyzwx")} = {rhs};'

def _disc_block(depth, conds, ind):
    """a list of lines at indentation `ind`: bool declarations, the translator's 4-line discard tests, unconditional discards, if / else blocks over a tested bool, switch
    labels, output writes, dm_blend0 guards, returns, comments, and the shapes that make discard_outputs give up (goto, reassigned / aliased bools, unbalanced braces)"""
    out = []
    for _ in range(rng.randint(1, 6 if depth else 9)):
        k = rng.randint(0, 17)
        c = ch(*conds) if conds else '_10'
        if k <= 1:
            v = f'_{rng.randint(10, 40)}'; conds.append(v)
            out.append(ind + f'bool {v} = {ch("in.m_9.x > 0.5", "_5 != 0u", "!(_6 < 1.0)", "gl_FrontFacing")};')
        elif k <= 3: out += [ind + f'if ({ch(c, "!" + c, c)})', ind + '{', ind + '    discard_fragment();', ind + '}']
        elif k == 4: out.append(ind + ch('discard_fragment();', 'discard_fragment();', 'discard_fragment(); // kill'))
        elif k <= 7 and depth < 3:
            out += [ind + f'if ({ch(c, c, "!" + c, "_99")})', ind + '{'] + _disc_block(depth + 1, list(conds), ind + '    ') + [ind + '}']
            if maybe(0.2): out += [ind + 'else', ind + '{'] + _disc_block(depth + 1, list(conds), ind + '    ') + [ind + '}']
        elif k == 8 and depth < 3:
            out += [ind + 'switch (_7)', ind + '{', ind + '    case 0:', ind + '    {'] + _disc_block(depth + 2, list(conds), ind + '        ') + [ind + '        break;', ind + '    }',
                    ind + ch('    default:', '    case 1u:', '    default :'), ind + '    {'] + _disc_block(depth + 2, list(conds), ind + '        ') + [ind + '    }', ind + '}']
        elif k <= 10:
            for _ in range(rng.randint(1, 3)): out.append(ind + _out_write())
            if maybe(0.6): out.append(ind + 'dm_blend0(out, dm_blend);')
            out.append(ind + 'return out;')
        elif k == 11: out += [ind + f'if ({c})', ind + '    ' + _out_write(), ind + 'return out;']   # an unbraced body: never stripped
        elif k == 12: out.append(ind + ch('// out.m_3 = float4(0.0);', '/* discard_fragment(); */', '/* a\n' + ind + 'b */', '/* unclosed', '// } {'))
        elif k == 13: out.append(ind + ch(f'{c} = false;', f'{c} |= _11;', f'{c}++;', f'thread bool* _p = &{c};', f'{c} == false;', f'{c} != _11;', 'goto end;', f'f(&{c});'))
        elif k == 14: out.append(ind + ch('{', '}', 'int _50 = 1;'))
        elif k == 15: out += [ind + 'for (int _i = 0; _i < 4; _i++)', ind + '{', ind + '    ' + _out_write(), ind + '}']
        elif k == 16: out.append(('\t' if maybe(0.5) else ind + '  ') + _out_write())
        else: out.append(ind + ch('float _51 = _5 * 2.0;', 'out.m_3 = float4(1.0);', 'dm_blend0(out, dm_blend);'))
    return out

@gen('discard_outputs')
def g_discard_outputs(args):
    conds = []
    body = ['    main0_out out = {};'] + _disc_block(0, conds, '    ') + [ch('    return out;', '    out.m_3 = float4(1.0);\n    dm_blend0(out, dm_blend);\n    return out;')]
    ret = ch('main0_out', 'main0_out', 'main0_out', 'main0_out', 'float4')
    params = ch('main0_in in [[stage_in]], constant uint& dm_blend [[buffer(30)]]', 'main0_in in [[stage_in]]', 'main0_in in [[stage_in]], thread bool& b', 'main0_in in [[stage_in]], constant uint& dm_blend [[buffer(30)]], uint _7 [[sample_id]]')
    text = (PRELUDE + 'struct main0_out\n{\n    float4 m_3 [[color(0)]];\n    float4 m_4 [[color(1)]];\n    uint m_5 [[color(2)]];\n};\n\nstruct main0_in\n{\n    float4 m_9 [[user(locn0)]];\n};\n\n'
            + f'fragment {ret} main0({params})\n{{\n' + '\n'.join(body) + '\n}\n')
    if maybe(0.05): text = text.replace('fragment main0_out main0(', 'static inline __attribute__((always_inline)) void dm_body_main0(thread main0_out& out)\n{\n}\n\nfragment main0_out main0(', 1)
    if maybe(0.05): text = text.replace('discard_fragment();', 'discard_fragment( );')
    return text

# ----------------------------------------------------------------------------------------------------------------------------- pool_arrays: row-fetch pools, BUFFER atomics, fences
_g_pool_prev = GENS['pool_arrays']
UNSAFE_ARRAY = ('template<typename T, size_t Num>\nstruct spvUnsafeArray\n{\n    T elements[Num ? Num : 1];\n    \n    thread T& operator [] (size_t pos) thread\n    {\n        return elements[pos];\n    }\n'
                '    constexpr const thread T& operator [] (size_t pos) const thread\n    {\n        return elements[pos];\n    }\n    \n    device T& operator [] (size_t pos) device\n    {\n'
                '        return elements[pos];\n    }\n    constexpr const device T& operator [] (size_t pos) const device\n    {\n        return elements[pos];\n    }\n};\n\n')

def g_pool153(args):
    mem, body, aid = [], [], 0
    pools = rng.sample([('fp_t_cb0_40000001', 'texture2d<float>', 4096), ('fp_t2d_cb0_40000001_u', 'texture2d<uint>', 4096), ('fp_t_cb0_40000001x', 'texture2d<float>', 4096),
                        ('fp_t_cb0_40000001_w', 'texture2d<float, access::read>', 4096), ('fp_t_cb0_40000001_3', 'texture3d<float>', 4096),
                        ('fp_tb_cb0_40000000', 'texture_buffer<uint, access::read_write>', 1048576), ('fp_i_cb0_40000000', 'texture2d<uint, access::read_write>', 1048576),
                        ('fp_t_cb0_40000000', 'texture2d<float>', 1048576), ('fp_s_cb0_40000000', 'sampler', 4096)], rng.randint(1, 4))
    for nm, ty, n in pools:
        mem.append(f'    array<{ty}, {n}> {nm} [[id({aid})]];'); aid += n
        for _ in range(rng.randint(1, 3)):
            idx = ch('_5', 'uint(_6)', '(_7 + 1)', 'a[_5]')
            e = f'spvDescriptorSet0.{nm}[{idx}]'
            if '_40000001' in nm:
                body.append(ch(f'    float4 _9 = {e}.read(uint2(_3, _4), 0);', f'    float4 _9 = {e}.read(uint2(_3, _4), uint(_2));', f'    float4 _9 = {e}.read(uint2(_3, _4));',
                               f'    float4 _9 = {e}.sample(s, float2(0.5));', f'    uint _8 = {e}.get_width();', f'    float4 _9 = {e}.read(uint2(f(_3, _4), 1u), 0);'))
            elif 'texture_buffer' in ty:
                body.append(ch(f'    uint _8 = {e}.atomic_fetch_add(uint(_3), 1u).x;', f'    {e}.atomic_store(uint(_3), uint4(2u));', f'    {e}.atomic_fetch_or(uint(_3));',
                               f'    spvImageFence({e});', f'    uint4 _9 = {e}.read(uint(_4));', f'    {e}.write(uint4(1u), uint(_3));', f'    {e}.atomic_compare_exchange_weak(uint(_3), &_8, 1u);'))
            elif ty == 'sampler': body.append(f'    sampler _s = {e};')
            elif 'access' in ty: body.append(ch(f'    uint _8 = {e}.atomic_fetch_add(uint2(_3, _4), 1u).x;', f'    uint4 _9 = {e}.read(uint2(0));', f'    spvImageFence({e});'))
            else: body.append(f'    float4 _9 = {e}.sample(s, float2(0.5));')
    if maybe(0.25): body.append(ch('    discard_fragment();', '    out.c = float4(1.0);', '    device uint* _p = nullptr;', '    const device uint* _q = x;'))
    head = ch('fragment main0_out main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])', 'fragment main0_out main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])',
              '[[early_fragment_tests]] fragment main0_out main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])', 'kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])')
    outs = ch('    float4 c [[color(0)]];', '    float4 c [[color(0)]];\n    float d [[depth(any)]];', '    float4 c [[color(0)]];\n    uint m [[sample_mask]];')
    return (PRELUDE + (UNSAFE_ARRAY if maybe(0.3) else '') + 'struct spvDescriptorSetBuffer0\n{\n' + '\n'.join(mem) + f'\n}};\n\nstruct main0_out\n{{\n{outs}\n}};\n\n' + head
            + '\n{\n    main0_out out = {};\n' + '\n'.join(body) + '\n    return out;\n}\n')
GENS['pool_arrays'] = lambda args: g_pool153(args) if maybe(0.4) else _g_pool_prev(args)

@gen('pool_early_variant')
def g_pool_early(args):
    """pool_arrays' output (args `arrays`: the step runs pool_arrays first) or raw text: the variant needs the exact POOL_MARK template, which only pool_arrays writes"""
    if maybe(0.8):
        args['arrays'] = True
        if maybe(0.3): return GENS['pool_arrays'](args)
        # a reading fragment shader (texture / row-fetch pools only): the variant is `standard` with SPIRV-Cross's spvUnsafeArray (its device accessor is not the shader's), `read_only` if it discards
        mem, body = [], []
        for i, (nm, ty) in enumerate(rng.sample([('fp_t_cb0_40000000', 'texture2d<float>'), ('fp_t_cb0_40000001', 'texture2d<float>'), ('fp_t2d_cb0_40000000_x', 'texture2d<float>'),
                                                 ('fp_s_cb0_40000000', 'sampler'), ('fp_i_cb0_40000000', 'texture2d<float, access::read>')], rng.randint(1, 3))):
            mem.append(f'    array<{ty}, {4096 if "4000000" in nm else 8}> {nm} [[id({i * 4096})]];')
            e = f'spvDescriptorSet0.{nm}[_5]'
            body.append(f'    sampler _s = {e};' if ty == 'sampler' else f'    float4 _9 = {e}.read(uint2(_3, _4), 0);' if '_40000001' in nm else f'    float4 _9 = {e}.sample(s, float2(0.5));')
        body += [ch('    discard_fragment();', '    out.c = _9;', '    out.c = _9;', '    if (_9.x < 0.5)\n    {\n        discard_fragment();\n    }', '    x.write(_9, uint2(0));', '    out.d = 0.5;')]
        return (PRELUDE + (UNSAFE_ARRAY if maybe(0.7) else '') + 'struct spvDescriptorSetBuffer0\n{\n' + '\n'.join(mem) + '\n};\n\nstruct main0_out\n{\n    float4 c [[color(0)]];\n' + ch('', '', '    float d [[depth(any)]];\n')
                + '};\n\n' + ch('', '', '', '[[early_fragment_tests]] ') + 'fragment main0_out main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])\n{\n    main0_out out = {};\n' + '\n'.join(body) + '\n    return out;\n}\n')
    return PRELUDE + (UNSAFE_ARRAY if maybe(0.5) else '') + 'fragment main0_out main0()\n{\n' + ch('    discard_fragment();\n', '    x.write(1);\n', '', '    atomic_fetch_add_explicit(p, 1u, memory_order_relaxed);\n') + '    return out;\n}\n'

# ----------------------------------------------------------------------------------------------------------------------------- fs_uint: depth gating
_g_fs_prev = GENS['fs_uint']
def g_fs_depth(args):
    mem = [f'    float gl_FragDepth [[depth({ch("any", "any", "greater", "less", "unknown")})]];']
    for i in range(rng.choice([0, 0, 1, 2])): mem.insert(rng.randint(0, len(mem)), f'    {ch("float4", "uint4", "int2", "half4")} m_{i} [[color({i})]];')
    if maybe(0.2): mem.append('    uint gl_SampleMask [[sample_mask]];')
    if maybe(0.1): mem.append('    float gl_FragDepth2 [[depth(any)]];')
    if maybe(0.1): mem.append('    float m_7;')
    stores = '    out.gl_FragDepth = 0.5;\n' + ''.join(f'    out.m_{i} = {ch("float4(1.0)", "uint4(2u)")};\n' for i in range(len(mem)) if maybe(0.5))
    params = ch('main0_in in [[stage_in]]', 'main0_in in [[stage_in]], float4 gl_FragCoord [[position]]', 'main0_in in [[stage_in]], float4 dm_fb0 [[color(0)]]')
    return (PRELUDE + 'struct main0_out\n{\n' + '\n'.join(mem) + '\n};\n\nstruct main0_in\n{\n    float4 m_9 [[user(locn0)]];\n};\n\n'
            + f'fragment main0_out main0({params})\n{{\n    main0_out out = {{}};\n{stores}    return out;\n}}\n')
GENS['fs_uint'] = lambda args: g_fs_depth(args) if maybe(0.5) else _g_fs_prev(args)

# ----------------------------------------------------------------------------------------------------------------------------- _screen_uv_vars (main0's body, from its own `{`)
def _uv_stmt(depth, ind):
    v = lambda: f'_{rng.randint(10, 60)}'
    k = rng.randint(0, 16)
    if k == 0: return [ind + f'float {v()} = gl_FragCoord.{ch("x", "y", "xy", "yx", "z", "w", "xyz")};']
    if k == 1: return [ind + f'float {v()} = in.m_{rng.randint(1, 4)}.{ch("w", "w", "x", "y")};']
    if k == 2: return [ind + f'float {v()} = {v()};']
    if k == 3: return [ind + f'float {v()} = {v()} * {ch("2.0", v(), "(*spvDescriptorSet0.fp_c4)._m0[1].x")};']
    if k == 4: return [ind + f'float {v()} = {ch("in.m_2.x", v())} / {ch(v(), "in.m_2.w", "in.m_3.w", "2.0")};']
    if k == 5: return [ind + f'float2 {v()} = float2({v()}, {v()});']
    if k == 6: return [ind + f'float2 {v()} = float2({v()},{v()});']
    if k == 7: return [ind + f'bool {v()} = gl_FragCoord.x > {v()};']
    if k == 8: return [ind + f'{v()} = {ch("dm_rtz_mul(" + v() + ", 0.5)", "fma(" + v() + ", 0.5, " + v() + ")", "clamp(" + v() + ", 0.0, 1.0)", "sqrt(" + v() + ")", v() + " - " + v(), v())};']
    if k == 9 and depth < 3: return [ind + f'if ({v()} > 0.0)', ind + '{'] + [s for _ in range(rng.randint(1, 3)) for s in _uv_stmt(depth + 1, ind + '    ')] + [ind + '}']
    if k == 10: return [ind + f'uint {v()} = as_type<uint>({v()});']
    if k == 11: return [ind + f'half2 {v()} = half2({v()}, {v()});']
    if k == 12: return [ind + f'float4 {v()} = spvDescriptorSet0.t.sample(s, {v()});']
    if k == 13: return [ind + f'float {v()} = {v()} / {v()};']
    if k == 14: return ['', ind + '// gl_FragCoord.x / _10']
    if k == 15: return [ind + f'int3 {v()} = int3({v()});']
    return [ind + f'float {v()} = rsqrt({v()});']

@gen('screen_uv')
def g_screen_uv(args):
    lines = ['{'] + [s for _ in range(rng.randint(2, 16)) for s in _uv_stmt(0, '    ')] + ['}']
    if maybe(0.1): lines = lines[1:]
    return '\n'.join(lines) + ch('\n', '', '\r\n')

# ----------------------------------------------------------------------------------------------------------------------------- pool names
_g_names_prev = GENS['pool_names']
GENS['pool_names'] = lambda args: _g_names_prev(args) + '\n' + '\n'.join(ch('fp_t_cb0_40000001', 'fp_t_cb0_40000001_x', 'a_cb0_400000011', 'fp_i_cb0_40000001', 'x_cb0_40000002', '_cb0_40000001')
                                                                     for _ in range(rng.randint(0, 4)))

if __name__ == '__main__': fuzz.main()
