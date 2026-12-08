#!/usr/bin/env python3
"""imgstats.py <engine tree> <library image>: how many files of a library image hold the idioms nxnative 34a7b06 added to the chain (what a comparison of two images did exercise)."""
import json, os, sys, collections
eng, img = sys.argv[1:3]
sys.path.insert(0, os.path.join(eng, 'dm/tools'))
import romfs  # noqa: E402
MARKS = {'.metal': {'dmsh_metalwa (KK3/KK9)': '// dmsh_metalwa:', 'KK3 ballot helper': 'dm_mwa_ballot(', 'KK9 guarded break': 'simd_active_threads_mask()) break',
                    'dm_atomic_add_f32': 'dm_atomic_add_f32(', 'dual-source main0_u (dm_du)': 'dm_du [[function_constant(', 'blend fix-up off (dm_blend_off)': 'dm_blend_off',
                    'F16 rounding in dm_rop': 'a 16-bit float target', 'dm_buffer_write': 'dm_buffer_write(', 'mesh #undef guard': '#undef DM_'},
         '.json': {'entry_u_dual': '"entry_u_dual"', 'mesh_stage.prim': '"prim": 1', 'img_pool binding': '"img_pool"', 'mesh_stage': '"mesh_stage"'}}
n = collections.Counter(); files = collections.Counter()
for e in romfs.Path(img).iterdir():
    ext = os.path.splitext(e.name)[1]
    if ext not in MARKS: continue
    files[ext] += 1
    t = e.read_bytes().decode('utf-8', 'replace')
    for k, m in MARKS[ext].items():
        if m in t: n[k] += 1
print(json.dumps({'files': dict(files), 'holding': dict(sorted(n.items()))}, indent=1))
