#!/usr/bin/env python3
"""Writes tests/fixtures/cryengine_fps.tsv: what the engine's `fps_target.find_cryengine_fps` (nxnative 34487b96) says of the synthetic modules of its own tests and of 600 changes of
them, one or two instructions at a time. `module` rows: what is not zero, as <offset>:<bytes>; `case` rows: the module, the changed words, the two globals (- without), the reason.

  <python 3> -I gen_cryengine_fps.py <upstream 34487b96 or later> <crate folder>
"""
import random, re, struct, sys

engine, crate = sys.argv[1:3]
sys.path[:0] = [f'{engine}/dm/tools', f'{engine}/dm/tools/tests']
import test_fps_target as t

T = t.CryEngineFpsTest()
images = [T.make_image(), T.make_image(rodata_scale=True), T.make_image(with_period=False), T.make_image(with_string=False), T.make_image(dup_maxfps=True), T.make_image(dup_period=True)]
code = [[a for a in range(0x1000, 0x2300, 4) if struct.unpack_from('<I', d, a)[0]] for d in images]
R = random.Random(34487)
NEAR = [t.RET, 0xd65f0fff, 0xd61f0100, 0xd63f0100, 0x14000002, 0x94000004, 0x34000048, 0x54000040, 0xd503201f, 0x2a1f03e3, 0xf9400008, 0xf9400109, 0xbd400280, 0x52807d09, 0x72a92e88, 0x5400000d]


def change(d, at):
    w = struct.unpack_from('<I', d, at)[0]
    return R.choice([w ^ 1 << R.randrange(32), w ^ 1 << R.randrange(5), w ^ 1 << R.randrange(5, 22), R.choice(NEAR), struct.unpack_from('<I', d, at + 4 * R.choice([-1, 1]))[0]])


rows = [(i, []) for i in range(len(images))]
for _ in range(600):
    i = R.choice([0, 0, 0, 1, 1, 4, 5])
    rows.append((i, [[a, change(images[i], a)] for a in R.sample(code[i], R.choice([1, 1, 2]))]))
cell = lambda v: '-' if v is None else f'{v:x}'
with open(f'{crate}/tests/fixtures/cryengine_fps.tsv', 'w') as f:
    for d in images:
        parts = [(m.start() & ~3, d[m.start() & ~3:m.end()].hex()) for m in re.finditer(rb'[^\0](?:.{0,64}[^\0])*', d, re.S)]
        f.write('module\t' + ' '.join(f'{a:x}:{h}' for a, h in parts) + '\n')
    n = 0
    for i, muts in rows:
        d = bytearray(images[i])
        for a, w in muts: struct.pack_into('<I', d, a, w)
        got, why = T._run(bytes(d)); n += got is not None and got[1] is not None
        f.write('\t'.join(['case', str(i), ' '.join(f'{a:x}:{w:x}' for a, w in muts), *map(cell, got or (None, None)), why]) + '\n')
print(f'{len(rows)} modules, {n} with both globals')
