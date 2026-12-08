#!/usr/bin/env python3
"""Writes tests/data/games/sync34-cpk-unity: Unity serialized files and a UnityFS bundle inside a CRI CPK (nxnative ca4ffed4): read by the CPK job, the file without a type tree
deferred to the second pass (`DeferredUnity`: its CPK entries scanned again with the trees the others lent), split by the engine's own split (`shader_device.split`, as
tools/gen_games.py does). Every byte is a PRNG's.

  SHADER_DEVICE_DIR=<folder with shader_device.py> PYTHONDONTWRITEBYTECODE=1 <python 3.14 with lz4> -I tools/gen_sync34_unity.py <engine root (the folder that holds dm/)> <crate folder>
"""
import os, sys
here = os.path.dirname(os.path.abspath(__file__))
sys.argv = [sys.argv[0], sys.argv[1], os.path.abspath(sys.argv[2]) + '/tests/data/games']
src = open(os.path.join(here, 'gen_games.py')).read()
exec(src[:src.index("rng = Rng(0xfeed)")])   # the engine (`ss`), shader_device (`sd`), make_game, the builders and the Unity serializer of tools/gen_vectors_containers.py
cp = open(os.path.join(here, 'gen_cpk.py')).read()
exec(cp[cp.index("# ---- CRI @UTF tables and CPK archives"):cp.index("# ---- Diablo III packages")])   # utf_table, chunk, cpk_file

rng = Rng(0x3434)
shader_layouts = [i for i, ((cid, h), _) in enumerate(KNOWN) if cid == 48]
def child(n, name): return next(k for k in n.kids if k.name == name)
def elem(n): return n.kids[0].kids[1]
li = [i for i in shader_layouts if elem(child(unityfs.known_tree(*KNOWN[i][0]), 'offsets')).type not in PRIM][0]   # a 2019.3+ layout: one program per subprogram
(cid, h), _ = KNOWN[li]
tree = unityfs.known_tree(cid, h)
def unity_file(seed, with_tree, stage_sets):
    progs = [mk_unity_program(rng, seed + 11 * k, st) for k, st in enumerate(stage_sets)]
    v = mk_shader_object(rng, tree, li, 201806140, progs)
    b = bytearray(); ser(tree, v, b)
    return mk_serialized(19, [(48, h, tree, with_tree)], [(100, 0, bytes(b))])
with_tree = unity_file(70000, True, [['vs', 'ps'], ['cs']])
without = unity_file(71000, False, [['vs', 'ps']])
cpk = cpk_file([
    ('assets', 'a.assets', without, None),              # no type tree yet: deferred, its entry scanned again in the second pass
    ('assets', 'b.assets', with_tree, None),            # its tree is lent to the file before it
    ('shader', 'c.bnsh', mk_bnsh(rng, 72000, 1, [{'vs', 'ps'}]), None),
])
make_game('sync34-cpk-unity', {'Data/data.cpk': cpk, 'Data/loose.assets': unity_file(73000, False, [['ps']])})
