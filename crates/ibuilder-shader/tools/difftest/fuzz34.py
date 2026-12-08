#!/usr/bin/env python3
"""fuzz34.py <out dir> [--seed N] [--n N] [--steps a,b,...]: fuzz.py's driver with the generators of the idioms nxnative 34a7b06 added to the chain (docs/SHADER-CHAIN-PORT.md):
dmsh_metalwa (KK3 ballots, KK9 loop breaks, the fail-closed paths), float_add_msl's bounds-checked loop (FLOAT_ADD_BOUND), first_store's bounded stores (s_bound, int(c) word 1),
pool_arrays' image pools and BUFFER pool writes, fs_uint's dual-source blending, dmsh_mesh.guards, dmsh_reflect.pool_fallback / pool_image. The Python is the oracle (stepdiff.py)."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fuzz
from fuzz import rng, ch, maybe, tmp, PRELUDE, gen, GENS

# ----------------------------------------------------------------------------------------------------------------------------- dmsh_metalwa
BALLOT_HELPER = ('inline uint4 spvSubgroupBallot(bool value)\n{\n    simd_vote vote = simd_ballot(value);\n'
                 '    // simd_ballot() returns a 64-bit integer-like object, but\n    // SPIR-V callers expect a uint4. We must convert.\n'
                 '    // FIXME: This won\'t include higher bits if Apple ever supports\n    // 128 lanes in an SIMD-group.\n'
                 '    return uint4(as_type<uint2>((simd_vote::vote_t)vote), 0, 0);\n}\n\n')
OTHER_HELPERS = ['inline bool spvSubgroupBallotBitExtract(uint4 ballot, uint bit)\n{\n    return !!extract_bits(ballot[bit / 32], bit % 32, 1);\n}\n\n',
                 'template<typename T>\ninline T spvSubgroupBroadcast(T value, ushort lane)\n{\n    return simd_broadcast(value, lane);\n}\n\n',
                 'static inline __attribute__((always_inline))\nuint spvSubgroupNoBallot(uint x)\n{\n    return x;\n}\n\n']

def _stmt(depth, names, lane):
    k = rng.randint(0, 12)
    pad = '    ' * depth
    c = ch('_5 > 1', 'x != 0u', 'gl_LocalInvocationID.x < 4u', 'any(v)', '(_6 & 1u) != 0u')
    if k <= 2: return [pad + f'uint4 _{rng.randint(10, 99)} = spvSubgroupBallot({c});']
    if k == 3: return [pad + f'uint4 _{rng.randint(10, 99)} = spvSubgroupBallot(spvSubgroupBallot({c}).x != 0u);']
    if k == 4: return [pad + f'uint _{rng.randint(10, 99)} = simd_sum(_{rng.randint(1, 9)});']
    if k == 5 and names: return [pad + f'_{rng.randint(10, 99)} = {ch(*names)}({ch("x", "1u", "_3", "")});']
    if k == 6: return [pad + ch('// a comment: break;', '/* break; */ int _1 = 0;', 'float _2 = 1.0;', 'x = y;')]
    if k == 7 and depth < 4:
        head = ch('for (int _i = 0; _i < 4; _i++)', 'while (true)', 'for (;;)', 'do', 'switch (_7)')
        body = [pad + head, pad + '{']
        if head == 'switch (_7)':
            body += [pad + '    case 0:', pad + '    {']
            body += [s for _ in range(rng.randint(0, 2)) for s in _stmt(depth + 2, names, lane)]
            body += [pad + '        break;', pad + '    }', pad + '    default:', pad + '        break;']
        else:
            for _ in range(rng.randint(1, 3)): body += _stmt(depth + 1, names, lane)
            if maybe(0.7): body += [pad + '    if (' + c + ')', pad + '    {', pad + '        break;', pad + '    }']
            if maybe(0.2): body += [pad + '    if (' + c + ') break;']
            if maybe(0.2): body += [pad + '    if (' + c + ') { break; }']
        body += [pad + ('} while (' + c + ');' if head == 'do' else '}')]
        return body
    if k == 8: return [pad + 'if (' + c + ')', pad + '{', pad + '    break;', pad + '}'] if maybe(0.3) else [pad + 'if (' + c + ') { _1 = 2; }']
    if k == 9: return [pad + f'bool _{rng.randint(10, 99)} = quad_any({c});']
    if k == 10: return [pad + 'uint4 _b = spvSubgroupBallot((' + c + ');'] if maybe(0.15) else [pad + 'int _3 = 1;']   # an unbalanced call
    return [pad + f'int _{rng.randint(10, 99)} = _{rng.randint(1, 9)} + 1;']

@gen('metalwa')
def g_metalwa(args):
    text = PRELUDE if maybe(0.95) else PRELUDE.replace('using namespace metal;\n', '')
    if maybe(0.8): text += BALLOT_HELPER
    for h in OTHER_HELPERS:
        if maybe(0.3): text += h
    names = []
    lane = 'gl_SubgroupInvocationID'
    for i in range(rng.randint(0, 3)):
        nm = f'helper{i}' if maybe(0.95) or not names else names[0]
        params = ch('thread uint& x', 'uint x, thread const float4& v', '', f'uint x, uint {lane}', 'device uint* p, uint i', 'thread uint& x, constant uint& c')
        body = [s for _ in range(rng.randint(1, 4)) for s in _stmt(1, names, lane)]
        attr = ch('static inline __attribute__((always_inline))\n', 'static inline __attribute__((always_inline))\n', '', 'static __attribute__((noinline))\n')
        ret = ch('uint', 'void', 'uint4')
        tail = ['    return 0u;'] if ret == 'uint' else (['    return uint4(0u);'] if ret == 'uint4' else [])
        sig = f'{ret} {nm}({params})'
        if maybe(0.04): sig = f'{ret} {nm}(\n    {params})'   # a signature on two lines: functions() does not parse it
        text += attr + sig + '\n{\n' + '\n'.join(body + tail) + '\n}\n\n'
        names.append(nm)
    kind = rng.randint(0, 9)
    lane_param = ch('', '', f', uint {lane} [[thread_index_in_simdgroup]]', ', uint lane_id [[thread_index_in_simdgroup]]', f', uint {lane}')
    if kind <= 4: entry = f'kernel void main0(uint3 gl_LocalInvocationID [[thread_position_in_threadgroup]]{lane_param})'
    elif kind <= 6: entry = ch('', '[[ early_fragment_tests ]] ', '[[early_fragment_tests]]\n') + f'fragment main0_out main0(main0_in in [[stage_in]]{lane_param})'
    elif kind == 7: entry = f'[[mesh]] void main0(uint gl_LocalInvocationIndex [[thread_index_in_threadgroup]]{lane_param})'
    elif kind == 8: entry = f'vertex main0_out main0(main0_in in [[stage_in]]{lane_param})'   # a vertex function: left as it is
    else: entry = f'kernel void main0(){lane_param and ""}'
    body = [s for _ in range(rng.randint(1, 5)) for s in _stmt(1, names, lane)]
    if maybe(0.05): body.append(f'    uint _z = {lane};')   # an entry point naming the lane in its body
    text += entry + '\n{\n' + '\n'.join(body) + '\n}\n'
    if maybe(0.03): text = '// dmsh_metalwa: KK9 (marked)\n' + text
    if maybe(0.04): text += '\nkernel void main0()\n{\n}\n'   # two functions of one name
    return text

# ----------------------------------------------------------------------------------------------------------------------------- float_add_msl: the bounds-checked loop
_g_fadd_plain = GENS['float_add_msl']
def g_fadd_bound(args):
    out = [PRELUDE if maybe(0.95) else '#include <metal_stdlib>\n', 'kernel void main0()\n{\n']
    for _ in range(rng.randint(1, 3)):
        ind_ = ' ' * ch(0, 4, 4, 8); ids = rng.sample(range(10, 99), 12)
        again, c1, old, summ, c2, want, res, seen, found = [f'_{i}' for i in ids[:9]]
        cond = ch(f'uint(_5) < (*spvDescriptorSet0.cp_sl)._m0[0].x', '_6 < _7', 'x')
        cond2 = cond if maybe(0.9) else cond + ' '
        buf = ch('(*spvDescriptorSet0.cp_s0)._m0', '(*spvDescriptorSet0.cp_s1)._m0')
        buf2 = buf if maybe(0.9) else '(*spvDescriptorSet0.cp_s7)._m0'
        idx = ch('_5', 'int(_8)', '1')
        def at(cv):
            r = rng.randint(0, 2)
            return f'{cv} ? {idx} : 0' if r == 0 or idx != '1' else (f'int({cv})' if r == 1 else f'{cv} ? 1 : 0')
        valtxt = ch('_5', 'fma(a, b, c)', 'x.y', '1.0')
        sumline = ch(f'{old} + {valtxt}', f'{old} + {valtxt}', f'spvFAdd({old}, {valtxt})', f'{old} - {valtxt}')
        L = [f'bool {again};', 'do', '{', f'    bool {c1} = {cond};', f'    float {old} = as_type<float>({c1} ? {buf}[{at(c1)}] : 0u);', f'    float {summ} = {sumline};',
             f'    bool {c2} = {cond2.replace(c1, c2)};', f'    uint {want} = as_type<uint>({old});', f'    uint {res};', f'    if ({c2})', '    {', f'        uint {seen};', '        do', '        {',
             f'            {seen} = {want};',
             f'        }} while (!atomic_compare_exchange_weak_explicit((device atomic_uint*)&{buf2}[{at(c2)}], &{seen}, as_type<uint>({summ}), memory_order_relaxed, memory_order_relaxed) && {seen} == {want});',
             f'        {res} = {seen};', '    }', '    else', '    {', f'        {res} = 0u;', '    }', f'    uint {found} = {res};', f'    {again} = int({found}) != as_type<int>({old});', f'}} while ({again});']
        if maybe(0.08): del L[rng.randrange(len(L))]
        if maybe(0.06): L[rng.randrange(len(L))] += ' '
        out.append('\n'.join(ind_ + l for l in L) + '\n')
        out.append(fuzz.distractor() + '\n')
    out.append('}\n')
    t = ''.join(out)
    if maybe(0.05): t = t.replace('using namespace metal;', '#define DM_ATOMIC_ADD_F32\nusing namespace metal;')
    return t
GENS['float_add_msl'] = lambda args: g_fadd_bound(args) if maybe(0.5) else _g_fadd_plain(args)

# ----------------------------------------------------------------------------------------------------------------------------- first_store: bounded stores
_g_first_plain = GENS['first_store']
def g_first_bound(args):
    t = _g_first_plain(args)
    # turn some plain stores `(*spvDescriptorSet0.cp_sN)._m0[W] = V;` of the guarded blocks into the MetalStorageBounds form
    lines = t.split('\n'); out = []
    for l in lines:
        s = l.strip()
        if s.startswith('(*spvDescriptorSet0.cp_s') and '._m0[' in s and maybe(0.6):
            ind_ = l[:len(l) - len(l.lstrip())]
            buf, rest = s.split('._m0[', 1)
            w, val = rest.split('] = ', 1)
            c = f'_{rng.randint(400, 499)}'
            form = rng.randint(0, 3)
            ix = f'{c} ? {w} : 0' if form == 0 else (f'int({c})' if form == 1 and w == '1' else (w if form == 2 else f'int({c})'))
            cmp_ = ch(f'uint({rng.randint(0, 9)}) < (*spvDescriptorSet0.cp_sl)._m0[{rng.randint(0, 3)}].{ch("x", "y", "z", "w")}', '_5 < _6', f'1u < (*spvDescriptorSet0.cp_sl)._m0[0].q')
            out += [f'{ind_}bool {c} = {cmp_};', f'{ind_}if ({c})', f'{ind_}{{', f'{ind_}    {buf}._m0[{ix}] = {val}', f'{ind_}}}']
        else: out.append(l)
    return '\n'.join(out)
GENS['first_store'] = lambda args: g_first_bound(args) if maybe(0.5) else _g_first_plain(args)

# ----------------------------------------------------------------------------------------------------------------------------- pool_arrays: image pools, BUFFER writes
_g_pool_prev = GENS['pool_arrays']
def g_pool_images(args):
    mem, body, aid = [], [], 0
    pools = rng.sample([('cp_i3d_cb0_40000000_', 'texture3d<float, access::read_write>', 1048576), ('fp_i_cb0_40000000', 'texture2d<float, access::write>', 1048576),
                        ('fp_i2d_cb7_2A', 'texture2d<float, access::read>', 2048), ('fp_t_cb0_40000000', 'texture2d<float>', 1048576), ('fp_s_cb0_40000000', 'sampler', 4096),
                        ('fp_tb_cb0_40000000', 'texture_buffer<float, access::read_write>', 1048576), ('fp_tb_cb0_40000000_x', 'texture_buffer<uint>', 1048576),
                        ('xp_i_cb0_40000001', 'texture2d<float>', 4096)], rng.randint(1, 4))
    for nm, ty, n in pools:
        mem.append(f'    array<{ty}, {n}> {nm} [[id({aid})]];'); aid += n
        for _ in range(rng.randint(1, 3)):
            idx = ch('_5', 'uint(_6)', '(_7 + 1)')
            if 'texture_buffer' in ty:
                body.append(ch(f'    spvDescriptorSet0.{nm}[{idx}].write(float4(1.0), uint(_3));', f'    spvDescriptorSet0.{nm}[{idx}].write(uint4(a[1], b[2], c, d), uint(f(_1, _2)));',
                               f'    float4 _9 = spvDescriptorSet0.{nm}[{idx}].read(uint(_4));', f'    spvDescriptorSet0.{nm}[{idx}].write(float4(1.0));', f'    spvDescriptorSet0.{nm}[{idx}].write(v, c, 2);',
                               f'    uint _8 = spvDescriptorSet0.{nm}[{idx}].get_width();', f'    spvDescriptorSet0.{nm}[{idx}].write({{1, 2}}, uint(_3));'))
            elif ty == 'sampler': body.append(f'    sampler _s = spvDescriptorSet0.{nm}[{idx}];')
            elif 'access' in ty: body.append(ch(f'    spvDescriptorSet0.{nm}[{idx}].write(float4(1.0), uint2(0));', f'    float4 _9 = spvDescriptorSet0.{nm}[{idx}].read(uint2(0));'))
            else: body.append(f'    float4 _9 = spvDescriptorSet0.{nm}[{idx}].sample(s, float2(0.5));')
    if maybe(0.2): body.append(ch('    discard_fragment();', '    dm_buffer_write(x);', '    atomic_fetch_add_explicit(&x, 1u, memory_order_relaxed);'))
    frag = ch('fragment main0_out main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])', 'kernel void main0(constant spvDescriptorSetBuffer0& spvDescriptorSet0 [[buffer(0)]])')
    return PRELUDE + 'struct spvDescriptorSetBuffer0\n{\n' + '\n'.join(mem) + '\n};\n\nstruct main0_out\n{\n    float4 c [[color(0)]];\n};\n\n' + frag + '\n{\n' + '\n'.join(body) + '\n}\n'
GENS['pool_arrays'] = lambda args: g_pool_images(args) if maybe(0.4) else _g_pool_prev(args)

# ----------------------------------------------------------------------------------------------------------------------------- fs_uint: dual-source blending
@gen('fs_uint')
def g_fs_uint(args):
    tys = ['float4', 'float4', 'float', 'float2', 'float3', 'uint4', 'uint', 'int4', 'int2', 'half4']
    mem = []
    for i in range(rng.randint(1, 5)):
        c = ch(0, 1, 1, 2, 3, i, 8) if i else ch(0, 0, 0, 1)
        at = ch(f'[[color({c})]]', f'[[color({c})]]', f'[[color({c})]]', f'[[color({c}), index(0)]]', '', '[[depth(any)]]')
        mem.append(f'    {ch(*tys)} m_{i} {at};' if at else f'    {ch(*tys)} m_{i};')
    stores = ''.join(f'    out.m_{i} = {ch("float4(1.0)", "_5", "uint4(2u)")};\n' for i in range(len(mem)) if maybe(0.7))
    params = ch('main0_in in [[stage_in]]', 'main0_in in [[stage_in]], float4 gl_FragCoord [[position]]', 'main0_in in [[stage_in]], constant uint& b29 [[buffer(29)]]',
                'main0_in in [[stage_in]], float4 dm_fb0 [[color(0)]]')
    ret = 'main0_out' if maybe(0.95) else 'float4'
    return (PRELUDE + 'struct main0_out\n{\n' + '\n'.join(mem) + '\n};\n\nstruct main0_in\n{\n    float4 m_9 [[user(locn0)]];\n};\n\n'
            + f'fragment {ret} main0({params})\n{{\n    main0_out out = {{}};\n{stores}    return out;\n}}\n')

# ----------------------------------------------------------------------------------------------------------------------------- dmsh_mesh.guards, pool names
@gen('include_guards')
def g_guards(args):
    parts = []
    for _ in range(rng.randint(0, 5)):
        m = ch('DM_UWORD', 'DM_ATOMIC_ADD_F32', 'SPV_HELPER', 'X1', 'DM_UWORD')
        parts.append(ch(f'#ifndef {m}\n#define {m}\n', f'  #ifndef {m}\n\n  #define {m} 1\n', f'#ifndef {m}\n#define {m}X\n', f'#ifndef {m} \n#define {m}\n', f'#ifdef {m}\n#define {m}\n',
                        f'#ifndef {m}\n// x\n#define {m}\n') + 'static inline uint f() { return 0u; }\n#endif\n')
    return PRELUDE + ''.join(parts)

@gen('pool_names')
def g_pool_names(args):
    return '\n'.join(ch('cp_i3d_cb0_40000000_', 'fp_t_cb0_40000000', 'x_cb0_40000000', '_cb0_40000000', 'a_cb0_40000000_rgba8', 'a_cb0_400000001', 'fp_s_cb0_40000000x', 'cb0_40000000',
                        'fp_i2d_cb7_2A', 'Fp_i_cb0_40000000', 'fp_im', 'vp_i', '_i', 'fp1_i', 'a_cb0_40000000_cb0_40000000', 'p_x_cb0_40000000_') for _ in range(rng.randint(1, 8)))

if __name__ == '__main__': fuzz.main()
