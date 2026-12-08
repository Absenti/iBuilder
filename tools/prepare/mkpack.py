#!/usr/bin/env python3
"""mkpack.py <library image> <out pack dir> <chain> <salt> <limit> [file ...]: a SALTED copy of a game's library, for the Mac proof of « Préparer les shaders » (docs/SHADERS-PREPARE.md).

Why: on this Mac Metal's compile cache is shared by every process of the user (<cache>/com.apple.metal/<gpu>/libraries.data, about 1 GB, rotated), so a library any program compiled
earlier with the same text and options is a hit for everyone. A proof of "cold, then prepared, then a hit" needs sources nobody compiled: this writes the first <limit> main libraries
(`*_b.metal`, in the image's own order; 0 = all of them) as LOOSE files in <out>/b-<chain>/, each with a first line `// proof-salt <salt>`, which the host reads before the image's bytes
(msl_data: a loose file wins) and the preparation's plan reads the same way. The image itself (reflection, the other libraries) is not copied: the caller clones it beside the folder
(`cp -c`, free on APFS). The extra files (shader_map.tsv, the lists) are copied from the given paths into <out>.
"""
import os, shutil, struct, sys

def main():
    img, out, chain, salt, limit = sys.argv[1:6]
    limit = int(limit)
    f = open(img, 'rb')
    h = f.read(32)
    assert h[:8] == b'DMROMFS1', 'not an image'
    ioff, isz, n = struct.unpack('<QQQ', h[8:32])
    f.seek(ioff); idx = f.read(isz)
    pool = n * 24
    first, count = struct.unpack('<QQ', idx[:16])
    names = []
    for i in range(first, first + count):
        a, b, no, nl, t = struct.unpack('<QQIHB', idx[i * 24:i * 24 + 23])
        name = idx[pool + no:pool + no + nl].decode()
        if t == 1 and name.endswith('_b.metal'):
            names.append((name, a, b))
    if limit:
        names = names[:limit]
    d = os.path.join(out, 'b-' + chain)
    os.makedirs(d, exist_ok=True)
    head = ('// proof-salt %s\n' % salt).encode()
    for name, a, b in names:
        f.seek(a)
        with open(os.path.join(d, name), 'wb') as o:
            o.write(head); o.write(f.read(b))
    for extra in sys.argv[6:]:
        shutil.copy(extra, out)
    print('%d salted main libraries in %s' % (len(names), d))

main()
