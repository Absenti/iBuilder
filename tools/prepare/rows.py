#!/usr/bin/env python3
"""rows.py <library image> <pso_manifest.tsv> <limit> [<folder of loose .metal files>]: the first <limit> R rows (render pipelines) of a seed list whose vertex and fragment libraries are both
in the library (a subset library holds a fraction of a game's shaders), as a list the host's prepare step reads (DM_PSO_MANIFEST), on stdout. For the pipeline half of the proof of
« Préparer les shaders » (tools/prepare/run-pso.sh): what the engine's own prewarm builds while the game runs, and what 0414's pipeline archive and Metal's cache give the next time."""
import struct, sys, os

img, manifest, limit = sys.argv[1], sys.argv[2], int(sys.argv[3])
folder = sys.argv[4] if len(sys.argv) > 4 else None
f = open(img, 'rb')
h = f.read(32)
ioff, isz, n = struct.unpack('<QQQ', h[8:32])
f.seek(ioff); idx = f.read(isz)
pool = n * 24
first, count = struct.unpack('<QQ', idx[:16])
have = set()
for i in range(first, first + count):
    a, b, no, nl, t = struct.unpack('<QQIHB', idx[i * 24:i * 24 + 23])
    have.add(idx[pool + no:pool + no + nl].decode())
if folder:
    have |= set(os.listdir(folder))
out = 0
for line in open(manifest):
    c = line.rstrip('\n').split('\t')
    if len(c) < 2 or c[0] != 'R':
        continue
    raw = bytes.fromhex(c[1])
    vs = raw[0:24].split(b'\0')[0].decode(); fs = raw[24:48].split(b'\0')[0].decode()
    if (vs + '.metal') in have and (not fs or (fs + '.metal') in have):
        print(line.rstrip('\n'))
        out += 1
        if out >= limit:
            break
