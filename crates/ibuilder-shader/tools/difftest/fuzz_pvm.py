#!/usr/bin/env python3
"""Cases for the per-vertex attribute fallback (nxnative a659a750: dmsh_rewrite.per_vertex_prim, dmsh_pvm.select_locs, dmsh_pvm.variant) for stepdiff.py / step_diff,
and with --engine (the folder holding dm/) for a native mesh shader's (dmsh_pvm.mesh_variant).

    python3 fuzz_pvm.py <out dir> [--n N] [--seed S] [--engine DIR] [folder of *.metal ...]

The vertex shaders are the texts of tests/data/finish_cases.json with other outputs (types, widths, arrays, layer, viewport, point size), entry points and resources, whole and with a line lost; the
pixel shaders are written here, and the mesh shaders' texts by dmsh_meshstage.to_stage from random stage facts. The sources of a folder given after are read where they are (never copied): a fragment shader gets `per_vertex_prim`, a mesh shader `pvm_mesh`, any other the two others."""
import json, os, random, re, sys

args = sys.argv[1:]; out = os.path.abspath(args.pop(0)); N, SEED, ENGINE = 2000, 1, None
if '--engine' in args: i = args.index('--engine'); ENGINE = args[i + 1]; del args[i:i + 2]
if '--n' in args: i = args.index('--n'); N = int(args[i + 1]); del args[i:i + 2]
if '--seed' in args: i = args.index('--seed'); SEED = int(args[i + 1]); del args[i:i + 2]
os.makedirs(out, exist_ok=True); rnd = random.Random(SEED); rows = []
data = json.load(open(os.path.join(os.path.dirname(os.path.abspath(__file__)), '../../tests/data/finish_cases.json')))
VS = [x['msl'] for k in ('vlib', 'vsunit', 'vsentries') for x in data[k] if isinstance(x, dict) and isinstance(x.get('msl'), str) and 'struct main0_out' in x['msl']]
TYPES = ['float', 'float2', 'float3', 'float4'] * 4 + ['int', 'uint2', 'uint4', 'half', 'half3', 'short2', 'ushort4', 'bool', 'long']

def add(step, path, a): rows.append(f'{len(rows)}\t{step}\t{path}\t{json.dumps(a)}')
def put(text):
    p = os.path.join(out, f't{put.n}.metal'); put.n += 1; open(p, 'w', encoding='utf-8', newline='').write(text); return p
put.n = 0

def locs(k=None): return sorted(rnd.sample(range(32), k if k is not None else rnd.choice([0, 1, 1, 2, 3, 4, 6, 9])))

def vs_text():
    s = rnd.choice(VS)
    i = s.find('struct main0_out\n{\n'); j = s.find('\n};', i)
    if i >= 0 and j >= 0 and rnd.random() < .8:
        mem, l = [], 0
        for _ in range(rnd.choice([0, 1, 2, 3, 5, 8, 14, 22])):
            l += rnd.choice([1, 1, 1, 2, 4]); t = rnd.choice(TYPES); q = rnd.choice(['', '', '', ', flat', ', center_no_perspective']); n = rnd.choice([0, 0, 0, 0, 2, 3])
            mem.append(f'    {t} m_{l} [[user(locn{l}){q}]]{f" [{n}]" if n and rnd.random() < .5 else ""};' if not n or rnd.random() < .7 else f'    {t} m_{l} [{n}] [[user(locn{l}){q}]];')
        for t, p in (('    float gl_PointSize [[point_size]];', .15), ('    uint gl_Layer [[render_target_array_index]];', .15), ('    uint gl_ViewportIndex [[viewport_array_index]];', .1),
                     ('    float gl_ClipDistance [[clip_distance]] [%d];' % rnd.choice([1, 2, 6]), .2), ('    float4 gl_Position [[position, invariant]];', .2)):
            if rnd.random() < p and t.split(' [[')[0] not in s: mem.insert(rnd.randrange(len(mem) + 1), t)
        s = s[:j] + ''.join('\n' + m for m in mem) + s[j:]
    if rnd.random() < .2: s = re.sub(r'(\nvertex main0_out main0\w*\([^\n]*)\)\n', lambda m: m[1] + rnd.choice([', constant uint& k [[buffer(7)]]', ', texture2d<float> t0 [[texture(0)]], sampler s0 [[sampler(0)]]', ', uint bv [[base_vertex]]', ', constant uint& k [[buffer(12)]]', ', uint a [[amplification_id]]', ', array<texture2d<float>, 4> ts [[texture(1)]]']) + ')\n', s, count=rnd.choice([0, 1]))
    r = rnd.random()
    if r < .08:
        ls = s.split('\n'); del ls[rnd.randrange(len(ls))]; s = '\n'.join(ls)
    elif r < .12: s = s.replace('main0_in in [[stage_in]]', 'main0_in in [[stage_in]], uint gl_VertexIndex [[vertex_id]]', 1)
    return s

def ps_text():
    ls = locs(rnd.choice([0, 1, 1, 2, 3, 5])); d, b = '', ''
    for l in ls:
        at = l if rnd.random() > .02 else l + 1
        d += f'\n    vertex_value<float4> dm_pv{l} [[user(locn{at})]];'
        for _ in range(rnd.randrange(1, 7)): b += f'    out.m_0 += in.dm_pv{l}{rnd.choice([".get(vertex_index::first)", ".get(vertex_index::second)", ".get(vertex_index::third)", ".get(vertex_index::third)" , ".get(vertex_index::last)" if rnd.random() < .05 else ".get(vertex_index::first)"])}.{rnd.choice("xyzw")};\n'
    keep = '' if rnd.random() > .03 else '    vertex_value<float2> odd;\n'
    return ('#include <metal_stdlib>\nusing namespace metal;\n\nstruct main0_out\n{\n    float4 m_0 [[color(0)]];\n};\n\nstruct main0_in\n{\n    float4 m_9 [[user(locn31)]];' + d + '\n};\n\n'
            'fragment main0_out main0(main0_in in [[stage_in]])\n{\n    main0_out out = {};\n' + keep + b + '    return out;\n}\n')

KERNEL = """#include <metal_stdlib>
using namespace metal;
kernel void main0(%s)
{
    threadgroup spvUnsafeArray<uint, %d> _23;
    if (x) return;
    _23[0] = 1u;
}
"""
LANE = ['uint3 gl_LocalInvocationID [[thread_position_in_threadgroup]]', 'uint gl_LocalInvocationID_x [[thread_position_in_threadgroup]]', 'constant uint& k [[buffer(3)]]', 'uint3 gl_WorkGroupID [[threadgroup_position_in_grid]], uint q [[thread_index_in_simdgroup]]']

def mesh_text(ms):
    gen = lambda k: [(n, c) for n in sorted(rnd.sample(range(32), rnd.randrange(k))) for c in sorted(rnd.sample(range(4), rnd.randrange(1, 5)))]
    vertex, nsys = ([('psiz', 0)] if rnd.random() < .15 else []) + [(None, c) for c in range(4)] + gen(9), rnd.choice([0, 0, 0, 1])
    i = {'kind': 'ms', 'threads': rnd.choice([32, 32, 32, 8, 26]), 'payload': rnd.choice([4, 128, 256]), 'shared': 0, 'task': rnd.random() < .3, 'verts': rnd.choice([3, 3, 3, 3, 3, 3, 2, 1]), 'max_v': rnd.choice([1, 32, 64, 64, 128, 200, 256]),
         'max_p': rnd.choice([1, 32, 64, 126, 256]), 'vertex': vertex, 'primitive': gen(5) if rnd.random() < .4 else [], 'primitive_system': nsys, 'primitive_builtins': []}
    reads = None if rnd.random() < .4 else {n: rnd.randrange(16) for n in rnd.sample(range(32), rnd.randrange(10))}
    s = ms.to_stage(KERNEL % (rnd.choice(LANE), ms.memory(i)[1] // 4), i, reads)
    r = rnd.random()
    if r < .3: s = '\n'.join(' '.join(l.split()) for l in s.split('\n') if l.strip()) + '\n'   # as minify.rs leaves it
    elif r < .45: ls = s.split('\n'); del ls[rnd.randrange(len(ls) // 2, len(ls))]; s = '\n'.join(ls)
    elif r < .5: s = s.replace('dm_out.set_index(n,', 'dm_out.set_index(n + 0u,', rnd.choice([1, 2]))
    return s

if ENGINE:
    sys.dont_write_bytecode = True; sys.path.insert(0, os.path.join(ENGINE, 'dm/gfx/tools')); import dmsh_meshstage; made = 0
    while made < N:
        try: t = mesh_text(dmsh_meshstage)
        except ValueError: continue
        g = locs(); add('pvm_mesh', put(t), {'game': g, 'pair': rnd.choice([None, [], rnd.sample(g, rnd.randrange(len(g) + 1))])}); made += 1
for _ in range(N):
    p = put(vs_text()); g = locs(); add('pvm_select', p, {'game': g, 'pair': rnd.choice([None, [], rnd.sample(g, rnd.randrange(len(g) + 1))])})
    add('pvm_variant', p, {'locs': locs() if rnd.random() > .02 else [3, 40]})
    add('per_vertex_prim', put(ps_text()), {})
for d in args:
    for f in sorted(os.listdir(d)):
        if not f.endswith('.metal'): continue
        p = os.path.join(os.path.abspath(d), f); s = open(p, encoding='utf-8').read()
        if '\nfragment ' in s: add('per_vertex_prim', p, {})
        elif 'using dm_mesh_t = ' in s:
            for k in (1, 3): add('pvm_mesh', p, {'game': locs(k), 'pair': locs(1)})
        else:
            for k in (1, 3): add('pvm_select', p, {'game': locs(k), 'pair': None}); add('pvm_variant', p, {'locs': locs(k)})
open(os.path.join(out, 'cases.tsv'), 'w', encoding='utf-8').write('\n'.join(rows) + '\n')
print(len(rows), 'cases in', out, 'from', len(VS), 'vertex texts')
