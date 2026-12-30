#!/usr/bin/env python3
"""Writes tests/data/games/eight-*: one synthetic game for each container that eight games with a profile needed, split by the upstream engine's own `shader_split.py` (nxnative
76392a5e, which holds the eight), every byte generated here. The files are built with the fixtures of upstream's own tests.

  PYTHONDONTWRITEBYTECODE=1 DM_YAZ0_NATIVE=0 <python 3.14 with lz4> -I gen_eight.py <upstream 76392a5e> <crate folder> [game ...]
"""
import os, struct, sys

HERE = os.path.dirname(os.path.abspath(__file__))
# the programs, the NSO and `make_game` are gen_sync154.py's: everything above its first game
exec(compile(open(f'{HERE}/gen_sync154.py').read().split('\n# ---- 1. ')[0], 'gen_sync154.py', 'exec'))
for d in ('', 'dm/tools/fuzz', 'dm/gfx/tests', 'dm/tools/tests'): sys.path.insert(0, f'{engine}/{d}')
wanted = sys.argv[3:]


def game(name, files, **main):
    if not wanted or name in wanted: make_game(name, files, **main)


# ---- Street Fighter 6: the fifth SDF layout, in every form a PAK keeps an entry --------------------------------------------------
import test_kpka


def sdf(layout, entries):
    """`test_kpka.sdf` with entries that differ: [{slot: (control, code)}]"""
    base, size, lens, at = test_kpka.kpka.SDF_LAYOUTS[layout]
    d = bytearray(b'SDF\0' + struct.pack('<HH', 1, len(entries))).ljust(base + size * len(entries), b'\0')
    for i, stages in enumerate(entries):
        for slot, (ctl, code) in stages.items():
            struct.pack_into('<Q', d, base + size * i + 0x10 + 8 * slot, len(d))
            d += bytes(lens) + struct.pack('<II', len(ctl), len(code)) + bytes(at - lens - 8) + ctl + code
    return bytes(d)


def pak(entries):
    """[(path hash, compression, data)]"""
    packed = [d if c == 0 else zlib.compress(d, wbits=-15) if c == 1 else zstd.compress(d) for _, c, d in entries]
    t, at = b'', 16 + 0x30 * len(entries)
    for (h, c, d), z in zip(entries, packed): t += struct.pack('<Qqqqqq', h, at, len(z), len(d), c, 0); at += len(z)
    return b'KPKA' + struct.pack('<BBHII', 4, 2, 0, len(entries), 0) + t + b''.join(packed)


SF6 = 4
pair = lambda s: {0: N2('vs', s), 4: N2('ps', s + 1)}
game('eight-sf6', {
    're_chunk_000.pak': pak([
        (0x1111, 0, sdf(SF6, [pair(8100), {5: N2('cs', 8102)}, {0: N2('vs', 8103), 1: N2('hs', 8104), 2: N2('ds', 8105), 4: N2('ps', 8106)}])),
        (0x2222, 1, sdf(SF6, [pair(8110)])),
        (0x3333, 2, sdf(SF6, [{5: N2('cs', 8120 + i)} for i in range(5)])),
        (0x4444, 2, b'SDF\0' + bytes(12)),
        (0x5555, 0, clean(Rng(8130).bytes(3000)))]),
    're_chunk_000.pak.patch_001.pak': pak([(0x2222, 2, sdf(SF6, [pair(8140), pair(8142)]))])})


# ---- Owlboy: XNB effects behind their length and a zlib stream (.xnz) ------------------------------------------------------------
import test_shader_readers as readers

xnz = lambda b, n=None: struct.pack('<I', len(b) if n is None else n) + zlib.compress(b, 9)
v8, v10 = readers.xnb_effect(readers.mgfx_v8_effect()), readers.xnb_effect(readers.mgfx_v10_effect())
texture = lambda n: b'XNBS\x05\x01' + struct.pack('<I', 14 + n) + b'\x01' + readers.net_str(b'Microsoft.Xna.Framework.Content.Texture2DReader') + bytes(n)
game('eight-owlboy', {
    'Content/Effects/Water.xnz': xnz(v8), 'Content/Effects/Light.XNZ': xnz(v10), 'Content/Textures/a.xnz': xnz(texture(0x3000)),
    'Content/Textures/wrong.xnz': xnz(texture(0x800), 5), 'Content/Effects/wrong.xnz': xnz(v10, len(v10) + 1), 'Content/Effects/cut.xnz': xnz(v10)[:-6],
    'Content/plain.xnz': clean(Rng(8200).bytes(300))})


# ---- RichMan 10: UnityFS bundles under an XOR mask of 4 bytes ---------------------------------------------------------------------
import test_unity_text_glslc as unity

mask = lambda b, key: bytes(x ^ key[i & 3] for i, x in enumerate(b))
bundle = lambda name, stages, **k: unity.unity_bundle(unity.serialized_file([(name, glslc(stages))]), **k)
game('eight-richman10', {
    'Data/StreamingAssets/board.bytes': mask(bundle('shadow', [S('vs', 8300), S('ps', 8301)], info_at_end=True), b'\1\0\0\0'),
    'Data/StreamingAssets/dice.bytes': mask(bundle('dice', [S('vs', 8302), S('ps', 8303)]), b'\x12\x34\x56\x78'),
    'Data/StreamingAssets/cut.bytes': mask(bundle('cut', [S('vs', 8304)])[:-1], b'\1\0\0\0'),
    'Data/plain.bundle': bundle('plain', [S('vs', 8305), S('ps', 8306)]),
    'Data/sharedassets0.assets': unity.serialized_file([('level', glslc([S('vs', 8307)]))])},
    main_text=clean(Rng(8310).bytes(0x400)) + b'\0AABB\0AnimationClip\0AnimationCurve\0AudioClip\0\0' + bytes(0x200))


# ---- SnowRunner for Switch 2: Saber's shader caches under their Switch 2 names, with NVN2 records -------------------------------------
import test_split_saber as saber

record = lambda *stages: b''.join(saber.record(s) for s in stages)
game('eight-snowrunner', {
    'paks/shader.pak': bytes(saber.padded_archive([
        (r'[project]\prebuild\ounce64\common_ounce64_ui.sdc', saber.indexed([record(N2('vs', 8400), N2('ps', 8401)), record(N2('cs', 8402))])),
        (r'[project]\prebuild\ounce64\ounce64_glt.sdc', saber.indexed([record(N2('vs', 8403), N2('ps', 8404))], suffix=b'\1\2\5')),
        (r'[project]\prebuild\shaders_cache_mr\shadercacheounce.sdc', saber.combined(b'index' + record(N2('ps', 8405), N2('vs', 8400)))),
        (r'[project]\notes.txt', b'notes')])),
    'paks/shared_textures.pak': bytes(saber.padded_archive([('albedo.pct', clean(Rng(8406).bytes(900)))]))})


# ---- Kingdom Come: Deliverance: CryEngine paks whose members are Oodle streams (ZIP method 15), and one named in another case ------------
# The streams are stored Oodle blocks (cc 06, then the data), and what upstream asks the game's decoder of is answered by this script in the place of the Mac host
import test_split_cpck as cry

HOST = '''#!%s -I
import struct, sys
i, o = sys.stdin.buffer, sys.stdout.buffer
while h := i.read(16):
    n, want = struct.unpack('<QQ', h); d = i.read(n)
    ok = d[:2] == b'\\xcc\\x06' and len(d) == want + 2
    o.write(struct.pack('<Q', want if ok else 0) + (d[2:] if ok else b'')); o.flush()
''' % sys.executable


def cry_pak(members):
    """[(name, the name in the member's own header, method, data)]"""
    d, cd = bytearray(), bytearray()
    for name, local, method, data in members:
        z = data if method == 0 or not data else b'\xcc\x06' + data if method == 15 else zlib.compress(data, wbits=-15)
        h = struct.pack('<HHHHIII', 0, method, 0, 0, zlib.crc32(data), len(z), len(data)); v = 64 if method == 15 else 20
        cd += b'PK\1\2' + struct.pack('<HH', v, v) + h + struct.pack('<HHHHHII', len(name), 0, 0, 0, 0, 0, len(d)) + name.encode()
        d += b'PK\3\4' + struct.pack('<H', v) + h + struct.pack('<HH', len(local), 0) + local.encode() + z
    return bytes(d + cd + b'PK\5\6' + struct.pack('<HHHHIIH', 0, 0, len(members), len(members), len(cd), len(d), 0))


fxcb = lambda *stages: cry.cpck([(i, cry.stage_record(s)) for i, s in enumerate(stages)])
with tempfile.TemporaryDirectory() as tmp:
    host, run = f'{tmp}/host', subprocess.run
    open(host, 'w').write(HOST); os.chmod(host, 0o755)
    subprocess.run = lambda args, env, **k: run(args, env=dict(env, DM_OODLE_HOST=host, DM_OODLE_MODULES='none'), **k)
    game('eight-kingdom-come', {
        'Engine/shadercache.pak': cry_pak([
            ('shadercache/nx/cgvshaders/a.fxcb', 'shadercache\\nx\\cgvshaders\\a.fxcb', 15, fxcb(S('vs', 8500), S('vs', 8501))),
            ('shadercache/nx/cgpshaders/a.fxcb', 'shadercache\\nx\\cgpshaders\\a.fxcb', 8, fxcb(S('ps', 8502))),
            ('config/empty.cfg', 'config\\empty.cfg', 15, b'')]),
        'Data/objects.pak': cry_pak([
            ('Objects/a/b.cgf', 'objects\\a\\B.cgf', 15, glslc([S('vs', 8503), S('ps', 8504)])),
            ('textures/sky.dds.1', 'textures\\sky.dds.1', 15, clean(Rng(8505).bytes(700))),
            ('plain.dat', 'plain.dat', 0, glslc([S('ps', 8506)]))])})
    subprocess.run = run
    e = f'{out_root}/eight-kingdom-come/expected.json'
    if not wanted or 'eight-kingdom-come' in wanted: x = json.load(open(e)); x['oodle'] = True; json.dump(x, open(e, 'w'), indent=1, sort_keys=True)


# ---- Super Mega Baseball 3: PhyreEngine clusters in raw deflate streams cut in .mt files, listed by a .mt.index -------------------------
import test_split_metaltech as metal

tail = lambda p, n: (p[0] + b'\xaa' * n, p[1])
VSP, PSP, GSP, CSP = (f'PShader{s}Program' for s in ('Vertex', 'Fragment', 'Geometry', 'Compute'))
bare = lambda s: (lambda ctl: (ctl[:0x704] + u32(64) + ctl[0x708:], clean(Rng(s).bytes(64))))(S('cs', s)[0])   # compute code has no header here
scene = metal.build_ryhp_cluster([(VSP, 0x27, [tail(S('vs', 8600), 0x40), S('vs', 8601)]), ('PTexture2D', 9, [(clean(Rng(8602).bytes(5000)), b'')]), (PSP, 0x22, [tail(S('ps', 8603), 0x24)])]) \
    + bytes(20) + metal.build_ryhp_cluster([(CSP, 0x2e, [bare(8604)]), (GSP, 0x30, [S('gs', 8605)])])
z = metal.raw_deflate(scene)
game('eight-baseball', {
    'bigfly/scene.mt.index': metal.pack_mt_index(['scene_0.mt', 'scene_1.mt', 'scene_2.mt']),
    'bigfly/scene_0.mt': z[:3000], 'bigfly/scene_1.mt': z[3000:3002], 'bigfly/scene_2.mt': z[3002:],
    'bigfly/IMGUI.mt': metal.build_ryhp_cluster([(VSP, 0x27, [S('vs', 8606)]), (PSP, 0x22, [S('ps', 8607)])]),
    'bigfly/Root.mt': metal.raw_deflate(metal.build_ryhp_cluster([(PSP, 0x22, [S('ps', 8608)])])),
    'bigfly/LoadingScreenGuard.mt': b'', 'bigfly/sounds.mt.stream': clean(Rng(8609).bytes(300))})


# ---- Darksiders Warmastered Edition: the KPKl archive in main, and a bKPK one as a file ----------------------------------------------------
import test_split_keen_pak as keen

names = b'effects/fxaa.bnsh\0ui/scaleform.bnsh\0'
packed = keen.make_kpk([(bnsh([{'vs': S('vs', 8700), 'ps': S('ps', 8701)}]), True), (bnsh([{'cs': S('cs', 8702)}]), False), (clean(Rng(8703).bytes(5000)) + bytes(300), True), (names, False)])
big = keen.make_kpk([(bnsh([{'vs': S('vs', 8704), 'ps': S('ps', 8705)}]), True)], magic=b'bKPK', align=64, chunk_size=1024)
game('eight-darksiders', {'media/ui.pak': big, 'media/level.oppc': b'OBPK' + clean(Rng(8706).bytes(400)), 'media/text.bin': b'KPKl' + clean(Rng(8707).bytes(200))},
    main_text=clean(Rng(8710).bytes(0x800)), main_ro=b'\0PAKl\0KPKl\0bKPK\0' + bytes(45) + packed + bytes(64))
