#!/usr/bin/env python3
"""fuzz154.py <out dir> [--seed N] [--n N] [--steps a,b,...] [--chain-res DIR]: fuzz153.py's generators with those of the idioms nxnative 100a5f2 (NX2Apple v1.5.4-rc7) added to
the chain (docs/SHADER-CHAIN-PORT-v154.md): dmsh_rewrite.discard_unify (top-level 4-line discards, discarded early returns nested over recomputed SSA predicates, the end exit
before dm_blend0, and every fail-closed shape: else, nested discards, loops, stores, atomics, live returns, live `out.` accesses, reassigned predicates, goto, dm_disc),
discard_outputs' conjunct tracking over the same texts, float_add_msl's sized sparse storage loop (FLOAT_ADD_SPARSE) and sparse_storage_inline. The Python is the oracle (stepdiff.py)."""
import os, sys
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fuzz, fuzz153  # noqa: F401  (fuzz153 registers the 34a7b06 and 2b67b381 generators this one extends)
from fuzz import rng, ch, maybe, PRELUDE, gen, GENS


# ----------------------------------------------------------------------------------------------------------------------------- discard_unify
def _v(): return f'_{rng.randint(10, 400)}'


def _pure_decl(vars_, bools):
    """a scalar declaration discard_unify's SSA tracking reads: pure (abs, casts, `&&` pairs, `!`), or not (a call it does not know, an assignment inside)"""
    t = ch('bool', 'bool', 'bool', 'float', 'int', 'uint', 'half')
    v = _v()
    a = ch(*vars_) if vars_ else 'in.m_9.x'
    b = ch(*bools) if bools else 'gl_FrontFacing'
    if t == 'bool':
        rhs = ch(f'{a} > 0.0', f'{a} < 1.1754943508222875079687365372222e-38', f'!{b}', f'{b} && {ch(*bools) if bools else b}', f'!{b} && {b}', f'{b} || {b}',
                 f'{a} > {ch(*vars_) if vars_ else "0.5"}', f'isnan({a})', f'f({a})', f'{a} == 0.0', 'gl_FrontFacing', f'!!{b}', f'({b})', f'{b}&&{b}')
        bools.append(v)
    else:
        rhs = ch(f'abs({a})', f'fabs({a})', f'{a} * 2.0', f'{ch(*bools) if bools else "gl_FrontFacing"} ? 0.0 : {a}', f'sign({a})', f'sqrt({a})', f'float({a})',
                 f'as_type<float>({a})', f'{a}++', f'in.m_9.{ch("x", "y", "w")}', f't0.sample(s0, in.m_37.xy).{ch("x", "w")}')
        vars_.append(v)
    return f'    {t} {v} = {rhs};'


def _ret_block(conds, depth=None, clean=False):
    """a discarded early return: nested `if (c) {` over the given conditions, dead output writes and `return out;` (`clean`: only the shapes discard_unify takes)"""
    depth = depth or rng.randint(1, min(3, max(1, len(conds))))
    cs = [ch(*conds) for _ in range(depth)]
    L, ind = [], '    '
    for c in cs:
        L += [ind + f'if ({c})', ind + '{']; ind += '    '
    for _ in range(rng.choice([0, 0, 1, 2, 3])):
        L.append(ind + (ch('out.m_46.x = 0.0;', 'out.m_46 = float4(0.0);', 'out.m_48.xy = float2(_5);', 'dm_blend0(out, dm_blend);') if clean else
                        ch('out.m_46.x = 0.0;', 'out.m_46 = float4(0.0);', 'out.m_48.xy = float2(_5);', 'dm_blend0(out, dm_blend);', 'out.m_46 = f(_5);', 'out.m_46.x = 0.0; // dead',
                           '/* x */ out.m_46.x = 0.0;')))
    L.append(ind + ('return out;' if clean else ch('return out;', 'return out;', 'return out;', 'return out; ', 'return;')))
    for d in range(depth, 0, -1): L.append('    ' * d + '}')
    if not clean and maybe(0.04): L += ['    else', '    {', '    }']
    return L


@gen('discard_unify')
def g_discard_unify(args):
    clean = maybe(0.6)   # only the shapes discard_unify takes, so that most of these texts are unified
    vars_, bools, body = ['in.m_9.x', '_75'], [], ['    main0_out out = {};']
    if maybe(0.05): body.insert(0, '    bool dm_disc = false;')
    body.append('    float _75 = in.m_39.x;')
    body.append('    float4 _84 = t0.sample(s0, in.m_37.xy);')
    for _ in range(rng.randint(1, 4)): body.append(_pure_decl(vars_, bools))
    disc = []
    for _ in range(rng.randint(1, 4)):
        for _ in range(rng.randint(0, 3)): body.append(_pure_decl(vars_, bools))
        c = ch(*bools) if bools else '_10'
        c = ch(c, c, '!' + c)
        disc.append(c)
        body += ['    if (' + c + ')', '    {', '        discard_fragment();', '    }']
        if not clean and maybe(0.04): body += ['    else', '    {', '    }']
        k = rng.randint(0, 7 if clean else 14)
        if k <= 5:   # its discarded early return, on the same predicate or a recomputed one
            same = [c] if k <= 2 else disc + bools
            body += _ret_block(same, clean=clean)
        elif k == 6: body.append('    float4 _148 = t0.sample(s0, in.m_37.xy + float2(0.1, 0.2));')
        elif k == 7: body += ['    float _240 = in.m_9.y;', '    if (in.m_9.z > 0.5)', '    {', '        _240 = 0.0;', '    }']
        elif k == 8: body.append('    ' + ch('for (int i = 0; i < 2; i++) { _75 += 1.0; }', 'atomic_fetch_add_explicit((device atomic_uint*)0, 1u, memory_order_relaxed);',
                                         '(*spvDescriptorSet0.fp_s0)._m0[0] = 1u;', '(*spvDescriptorSet0.fp_s0)._m0[_5 == 1u ? 0 : 1] = 1u;', 'x.write(_84, uint2(0));',
                                         'out.m_46.x = 1.0;', 'goto end;', 'threadgroup_barrier(mem_flags::mem_none);', 'uint _9 = dmsh_raw_find(_5);',
                                         'device uint* _p = reinterpret_cast<device uint*>(_8);', 'while (false) {}', f'{ch(*bools) if bools else "_10"} = false;'))
        elif k == 9: body += ['    if (in.m_9.w > 0.5)', '    {', '        out.m_46 = float4(1.0);', '        return out;', '    }']
        elif k == 10: body += ['    if (in.m_9.w > 0.5)', '    {', '        if (' + c + ')', '        {', '            discard_fragment();', '        }', '    }']
        elif k == 11: body.append('    // discard_fragment(); return out;')
        elif k == 12: body += ['    if (' + c + ')', '    {', '        return out;', '    }', '    else', '    {', '        out.m_46.x = 2.0;', '    }']
    if maybe(0.3) and disc: body += _ret_block(disc + bools, clean=clean)
    tail = ch(['    out.m_46 = _84;', '    return out;'], ['    out.m_46 = _84;', '    dm_blend0(out, dm_blend);', '    return out;'], ['    return out;'],
              ['    out.m_46 = _84;', '    dm_blend0(out, dm_blend);', '', '    return out;'], ['    out.m_46 = _84;'])
    body += tail
    params = ch('main0_in in [[stage_in]], texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]]',
                'main0_in in [[stage_in]], texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]], constant uint& dm_blend [[buffer(30)]]',
                'main0_in in [[stage_in]], thread bool& b')
    ret = ch('main0_out', 'main0_out', 'main0_out', 'main0_out', 'float4')
    text = (PRELUDE + 'struct main0_out\n{\n    float4 m_46 [[color(0)]];\n    float4 m_48 [[color(1)]];\n};\n\nstruct main0_in\n{\n    float4 m_9 [[user(locn0)]];\n'
            '    float4 m_37 [[user(locn1)]];\n    float4 m_39 [[user(locn19), flat]];\n};\n\n' + f'fragment {ret} main0({params})\n{{\n' + '\n'.join(body) + '\n}\n')
    if maybe(0.05): text = text.replace('fragment main0_out main0(', 'static inline __attribute__((always_inline)) void dm_body_main0(thread main0_out& out)\n{\n}\n\nfragment main0_out main0(', 1)
    return text


# discard_outputs over the same texts: its 100a5f2 conjunct tracking (recomputed predicates under enclosing `if`s)
_g_disc_prev = GENS['discard_outputs']
GENS['discard_outputs'] = lambda args: g_discard_unify(args) if maybe(0.5) else _g_disc_prev(args)


# ----------------------------------------------------------------------------------------------------------------------------- float_add_msl: the sized sparse storage loop
_g_fadd_prev = GENS['float_add_msl']
def g_fadd_sparse(args):
    out = [PRELUDE if maybe(0.95) else '#include <metal_stdlib>\n', 'kernel void main0()\n{\n']
    for _ in range(rng.randint(1, 3)):
        ind_ = ' ' * ch(0, 4, 4, 8); ids = rng.sample(range(10, 99), 14)
        again, c1, old, summ, c2, want, new, res, seen, a2, result, seen2, found = [f'_{i}' for i in ids[:13]]
        cond = ch('uint(_5) < (*spvDescriptorSet0.cp_sl)._m0[0].x', '_6 < _7', 'x')
        cond2 = cond if maybe(0.9) else cond + ' '
        page = ch('spvDescriptorSet0.cp_sp, uint(_5)', 'p, _6', '_1, _2', 'a')   # the last: no `, ` -> no match
        buf = ch('(*spvDescriptorSet0.cp_s0)._m0', '(*spvDescriptorSet0.cp_s1)._m0')
        buf2 = buf if maybe(0.9) else '(*spvDescriptorSet0.cp_s7)._m0'
        idx = ch('_5', 'int(_8)', '1')
        idx2 = idx if maybe(0.9) else '_9'
        def at(cv, i):
            r = rng.randint(0, 2)
            return f'{cv} ? {i} : 0' if r == 0 or i != '1' else (f'int({cv})' if r == 1 else f'{cv} ? 1 : 0')
        load = ch(f'{c1} ? {buf}[{at(c1, idx)}] : 0u', f'select(0u, {buf}[{c1} ? {idx} : 0], {c1})', f'select(0u, {buf}[{idx}], {c1})')
        valtxt = ch('_5', 'fma(a, b, c)', 'x.y', '1.0')
        sumline = ch(f'{old} + {valtxt}', f'{old} + {valtxt}', f'spvFAdd({old}, {valtxt})', f'{old} - {valtxt}')
        sp = ch('\n', '\n', ' ', '\n\n')
        L = [f'bool {again};', 'do', '{', f'    bool {c1} = {cond};', f'    float {old} = as_type<float>(dmsh_sparse_storage_load({c1}, {page}, {load}));', f'    float {summ} = {sumline};',
             f'    bool {c2} = {cond2.replace(c1, c2)};', f'    uint {want} = as_type<uint>({old});', f'    uint {new} = as_type<uint>({summ});', f'    uint {res};', f'    if ({c2})',
             '    {', f'        uint {seen};', '        do', '        {', f'            {seen} = {want};',
             f'        }} while (!atomic_compare_exchange_weak_explicit((device atomic_uint*)&{buf2}[{at(c2, idx2)}], &{seen}, {new}, memory_order_relaxed, memory_order_relaxed) && {seen} == {want});',
             f'        {res} = {seen};', '    }', '    else', '    {', f'        ulong {a2} = dmsh_sparse_storage_address({page});', f'        uint {result};', f'        if ({a2} != 0ul)',
             '        {', f'            uint {seen2};', '            do', '            {', f'                {seen2} = {want};',
             f'            }} while (!atomic_compare_exchange_weak_explicit((device atomic_uint*)(reinterpret_cast<device uint*>({a2})), &{seen2}, {new}, memory_order_relaxed, memory_order_relaxed) && {seen2} == {want});',
             f'            {result} = {seen2};', '        }', '        else', '        {', f'            {result} = 0u;', '        }', f'        {res} = {result};', '    }',
             f'    uint {found} = {res};', f'    {again} = int({found}) != as_type<int>({old});', f'}} while ({again});']
        if maybe(0.08): del L[rng.randrange(len(L))]
        if maybe(0.06): L[rng.randrange(len(L))] += ' '
        text = '\n'.join(ind_ + l for l in L) + '\n'
        if sp != '\n' and maybe(0.3): text = text.replace('\n' + ind_ + '        ', sp + ind_ + '        ', 2)   # the `\s*` parts: other line breaks
        out.append(text)
        out.append(fuzz.distractor() + '\n')
    out.append('}\n')
    t = ''.join(out)
    if maybe(0.05): t = t.replace('using namespace metal;', '#define DM_ATOMIC_ADD_F32\nusing namespace metal;')
    if maybe(0.05): t = t.replace('dmsh_sparse_storage_address(', 'dmsh_sparse_storage_addr(')
    return t
GENS['float_add_msl'] = lambda args: g_fadd_sparse(args) if maybe(0.4) else _g_fadd_prev(args)


# ----------------------------------------------------------------------------------------------------------------------------- sparse_storage_inline
@gen('sparse_storage_inline')
def g_sparse_inline(args):
    args['stage'] = ch('cs', 'cs', 'ms', 'ps', 'vs', 'gs', 'ts')
    parts = [PRELUDE]
    for name in rng.sample(['load', 'store', 'address', 'load', 'find', 'loadx'], rng.randint(1, 4)):
        attr = ch(' inline __attribute__((always_inline))', ' inline __attribute__((always_inline))', '', ' __attribute__((noinline))', ' inline')
        ret = ch('uint', 'void', 'ulong', 'float4')
        sep = ch('\n', '\n', '\n', ' ')
        parts.append(f'static{attr}{sep}{ret} dmsh_sparse_storage_{name}(bool c, device uint* p, uint i)\n{{\n    return {ch("p[i]", "0u", "")};\n}}\n\n')
    if maybe(0.3): parts.append('static inline __attribute__((always_inline))\nuint dmsh_raw_find(uint a)\n{\n    return a;\n}\n\n')
    parts.append('kernel void main0()\n{\n    uint _5 = dmsh_sparse_storage_load(true, p, 1u);\n}\n')
    t = ''.join(parts)
    if maybe(0.05): t = t.replace('dmsh_sparse_storage_', 'dmsh_sparse_storag_')
    return t


if __name__ == '__main__': fuzz.main()
