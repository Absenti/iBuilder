#!/usr/bin/env python3
"""Writes tests/data/games/sync34-*: synthetic games for the readers of nxnative 34a7b06 that the port took after 033793f0 (tests/games.rs splits them at 1, 4 and 8 threads):
the pair tables (610baa4d geo_pairs.tsv, 685d2aec mesh_pairs.tsv, faf91a9d `# cover:` sections), nested zstd and EMZ members (6b352934, d67a69af), Fenrir NSGZ records (f90ba1de),
Monolith DMPA packages (d9a70339), DrinkBox SHADERS (df20cc25), VFS2 (ba82ccb9), Unreal Engine 3 wide chunks / control-first records / XCOM 2 shared buffers (811091e7, ba15f55d),
shadercache.nx (bd3fc779), MGFX v10 and raw-DEFLATE .zxnb (3bcf8213, 551228c9), Anvil / Scimitar forges (48781edc, c22289c0, 5e907fb8; v27 LZO1X through liblzo2, the Oodle chunks
end their job with the no-host line), and main's unaligned control sections (48781edc). Each game is a RomFS folder, an NSO `main` and a profile, every byte made here, split by the
UPSTREAM engine's own `shader_split.py` (its command line, J=2); `expected.json` as tools/gen_split_rest.py writes it.

  PYTHONDONTWRITEBYTECODE=1 <python 3.14 with lz4, liblzo2 installed> -I tools/gen_sync34.py <upstream tree (the folder that holds dm/)> <crate folder>
"""
import ctypes, ctypes.util, gzip, hashlib, json, os, shutil, struct, subprocess, sys, tempfile, zlib
from compression import zstd

engine, crate = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
out_root = crate + '/tests/data/games'
GAME = '0100TESTTEST0000'
GAME_TSV = f'title_id\t{GAME}\nshader_groups\t/Data/=data /Content/=content /DataPC/=forge\nshader_note\tsynthetic game\n'
PORT_LINE2 = '# column 5 records where each key first appears, a copy in the game before one in an add-on; no PC shader pairing supplied\n'
CTL, GFX, CS, GLSLC = bytes.fromhex('34127698'), bytes.fromhex('78563412'), bytes.fromhex('79563412'), bytes.fromhex('91688619')
SPH = {'vs': 1, 'hs': 2, 'ds': 3, 'gs': 4, 'ps': 5}
STAGES = ['vs', 'hs', 'ds', 'gs', 'ps', 'cs']
u32, u64 = (lambda v: struct.pack('<I', v)), (lambda v: struct.pack('<Q', v))
def sha(b): return hashlib.sha256(b).hexdigest()


class Rng:   # xorshift64*, so the bytes do not depend on Python's random module
    def __init__(self, s): self.s = s or 1
    def u64(self):
        x = self.s; x ^= x >> 12; x ^= (x << 25) & (2**64 - 1); x ^= x >> 27; self.s = x
        return (x * 0x2545F4914F6CDD1D) & (2**64 - 1)
    def bytes(self, n): return bytes(self.u64() >> 56 for _ in range(n))


MAGICS = (CTL, GLSLC, GFX, CS, b'\x28\xb5\x2f\xfd', b'BTCD', b'BNSH', b'BAHS', b'MGFX', b'HNSH', b'SLCT', b'NVNsh', b'Ninty', b'NXVS', b'NXFS', b'NXCS', b'NXGS', b'NXHS', b'NXDS',
          b'ZCTT', b'RAHS', b'Yaz0', b'SARC', b'PACx', b'NSGZ', b'UNIS', b'GPUC', b'#EMZ', b'VFS2', b'SHAD', b'HSPK', b'DMPA', b'HCPS', b'xbc1', b'scim', b'\x33\xaa\xfb\x57', b'\xc1\x83\x2a\x9e', b'BMSG')


def clean(b):   # no magic a reader looks for inside random bytes
    b = bytearray(b)
    for m in MAGICS:
        i = b.find(m)
        while i >= 0: b[i] ^= 0x55; i = b.find(m, i + 1)
    return bytes(b)


def program(st, seed, nctl=0x880, ncode=None):
    """(control section, code area) of one NVN stage"""
    r = Rng(seed * 7919 + 13)
    code = bytearray(CS if st == 'cs' else GFX) + clean(r.bytes(0x2c))
    if st != 'cs':
        sph = bytearray(clean(r.bytes(0x50))); struct.pack_into('<I', sph, 0, (SPH[st] << 10) | 1 | (0x40 if st == 'vs' else 0x20))
        if st == 'ps': sph[0x18] = 1
        code += sph
    code += clean(r.bytes((ncode or 0x40 + 8 * (seed % 5) + len(code)) - len(code)))
    ctl = bytearray(clean(r.bytes(nctl))); ctl[:4] = CTL
    c = bytearray(ctl); c[4:] = clean(bytes(c[4:])); ctl = c
    struct.pack_into('<I', ctl, 0x20, nctl); struct.pack_into('<I', ctl, 0x704, len(code))
    ctl[0x748:0x758] = bytes(16)
    if st == 'cs': struct.pack_into('<3I', ctl, 0x748, 64, 1, 1); struct.pack_into('<I', ctl, 0x754, 0x100)
    return bytes(ctl), bytes(code)


def nvn2(st, seed, nctl=0xe0, ncode=0x100):
    """(control section, code area) of one NVN2 stage: version 0xc9, its length at +0x30, the code's at +0x44, the stage byte at +0x56 (5 cs, 6 ts, 7 ms), the SPH word at the code's start"""
    r = Rng(seed * 104729 + 7)
    code = bytearray(clean(r.bytes(ncode)))
    if st in SPH: struct.pack_into('<I', code, 0, (SPH[st] << 10) | 1)
    ctl = bytearray(clean(r.bytes(nctl))); ctl[:8] = CTL + b'\xc9\0\0\0'
    struct.pack_into('<I', ctl, 0x30, nctl); struct.pack_into('<I', ctl, 0x44, len(code)); ctl[0x56] = {'cs': 5, 'ts': 6, 'ms': 7}.get(st, 0)
    if st == 'cs': struct.pack_into('<3I', ctl, 0x58, 32, 1, 1)
    return bytes(ctl), bytes(code)


def glslc(stages):
    d = bytearray(0x90 * (len(stages) + 1)); d[:4] = GLSLC; struct.pack_into('<I', d, 0x4c, len(stages))
    for i, (ctl, code) in enumerate(stages):
        at = len(d); d += ctl + code
        h = 0x90 + 0x90 * i; struct.pack_into('<III', d, h, len(ctl) + len(code), at, 0); struct.pack_into('<4I', d, h + 0x30, 0, len(ctl), len(code), len(ctl))
    struct.pack_into('<I', d, 0x44, len(d))
    return bytes(d)


def bnsh(variations):
    """A BNSH at 0: variations = [{stage: (ctl, code)}], the graphics / compute stages in their slots, NVN2's task and mesh stages at the program's +0x40 / +0x48"""
    d = bytearray(0x100); d[0:8] = b'BNSH\0\0\0\0'; d[0x60:0x64] = b'grsc'
    pvar = 0x100; d[0x7c:0x80] = u32(len(variations)); d[0x80:0x88] = u64(pvar)
    d += bytes(0x40 * len(variations))
    for v, stages in enumerate(variations):
        prog = len(d); d += bytes(0x50)
        d[pvar + 0x40 * v + 0x10:pvar + 0x40 * v + 0x18] = u64(prog)
        for st, (ctl, code) in stages.items():
            slot = {'ts': 0x40, 'ms': 0x48}.get(st, 8 + 8 * STAGES.index(st) if st in STAGES else None)
            sc = len(d); d += bytes(0x20)
            pctl = len(d); d += ctl
            pcode = len(d); d += code
            d[sc + 8:sc + 0x20] = struct.pack('<QQII', pctl, pcode, len(code), len(ctl))
            d[prog + slot:prog + slot + 8] = u64(sc)
        d += bytes(-len(d) % 16)
    d[0x1c:0x20] = u32(len(d))
    return bytes(d)


def sarc(members):
    """a SARC as tools/gen_vectors_containers.py mk_sarc writes it (hashless node ids, named nodes, 4-aligned data)"""
    n = len(members)
    names = b''; offs = []
    for nm, _ in members:
        offs.append(len(names) // 4); b = nm.encode() + b'\0'; b += bytes((-len(b)) % 4); names += b
    sfat = b'SFAT' + struct.pack('<HHI', 12, n, 0x65)
    data, ents = b'', b''
    for i, (nm, m) in enumerate(members):
        data += bytes((-len(data)) % 4); st = len(data); data += m
        ents += struct.pack('<IIII', i, 0x01000000 | offs[i], st, st + len(m))
    sfnt = b'SFNT' + struct.pack('<HH', 8, 0) + names
    doff = 0x14 + len(sfat) + len(ents) + len(sfnt); doff += (-doff) % 4
    body = b'SARC' + struct.pack('<HHII', 0x14, 0xfeff, doff + len(data), doff) + struct.pack('<I', 0x100) + sfat + ents + sfnt
    return body + bytes(doff - len(body)) + data


def nso(text):
    h = bytearray(0x100); h[:4] = b'NSO0'
    end = (len(text) + 0xfff) & ~0xfff
    for i, (fo, mo, sz) in enumerate([(0x100, 0, len(text)), (0x100 + len(text), end, 0), (0x100 + len(text), end, 0)]):
        h[0x10 + 0x10 * i:0x1c + 0x10 * i] = struct.pack('<III', fo, mo, sz)
    return bytes(h) + text


def make_game(name, files, main_extra=b'', mod0=False):
    g = f'{out_root}/{name}'; shutil.rmtree(g, ignore_errors=True); os.makedirs(g + '/RomFS')
    for p, b in files.items():
        os.makedirs(os.path.dirname(f'{g}/RomFS/{p}'), exist_ok=True); open(f'{g}/RomFS/{p}', 'wb').write(b)
    text = Rng(9).bytes(0x1000) + bytes(main_extra) + Rng(10).bytes(0x200)
    head = bytearray(clean(text[:0x1000]))
    if mod0:   # raw_shaders reads the module's relocations: a MOD0 at 8 whose dynamic section (at 0x20) is one DT_NULL
        head[4:8] = u32(8); head[8:12] = b'MOD0'; head[12:16] = struct.pack('<i', 0x18); head[0x20:0x30] = bytes(16)
    open(g + '/main', 'wb').write(nso(bytes(head) + bytes(main_extra) + clean(text[0x1000 + len(main_extra):])))
    os.makedirs(f'{g}/profile/{GAME}'); open(f'{g}/profile/{GAME}/game.tsv', 'w').write(GAME_TSV)
    work = tempfile.mkdtemp(); os.makedirs(work + '/tables')
    tables = ['shader_map.tsv', 'shader_facts.tsv', 'shader_pairs.tsv', 'pso_pairs.tsv']
    env = dict(os.environ, DM_GAMES_DIR=g + '/profile', DM_GAMES_FIRST='1', DM_GAME=GAME, J='2', PYTHONDONTWRITEBYTECODE='1')
    env.pop('DM_OODLE_HOST', None); env.pop('DM_OODLE_MODULES', None)
    p = subprocess.run([sys.executable, '-I', engine + '/dm/gfx/tools/shader_split.py', g + '/RomFS', g + '/main', work + '/pkg'] + [f'{work}/tables/{t}' for t in tables],
                       env=env, capture_output=True, text=True)
    if p.returncode: sys.exit(f'{name}: the Python split failed ({p.returncode}): {p.stdout[-2000:]} {p.stderr[-2000:]}')
    log = [l.replace(g + '/RomFS', '@ROMFS@').replace(g, '@GAME@') for l in p.stdout.splitlines() if not l.startswith('progress')]
    expected = {}
    for sub in ('pkg', 'tables'):
        for fn in sorted(os.listdir(f'{work}/{sub}')):
            b = open(f'{work}/{sub}/{fn}', 'rb').read()
            if fn == 'shader_map.tsv':
                lines = b.decode().splitlines(keepends=True); lines[1] = PORT_LINE2; b = ''.join(lines).encode()
            expected[f'{sub}/{fn}'] = sha(b)
    n = sum(1 for l in open(f'{work}/tables/shader_map.tsv') if not l.startswith(('#', 'package\t')))
    json.dump({'shaders': n, 'files': expected, 'dlc': [], 'updates': [], 'log': log}, open(g + '/expected.json', 'w'), indent=1, sort_keys=True)
    shutil.rmtree(work)
    print(name, n, 'shaders', len(expected), 'files;', *log, sep='\n  ')


S, N2 = program, nvn2

# ---- the pair tables: vertex / geometry variations, task / mesh / pixel triples, single-stage covers ------------------------------------------------
make_game('sync34-pairs', {
    'Data/geo.bnsh': bnsh([{'vs': S('vs', 1), 'gs': S('gs', 2)}, {'vs': S('vs', 3), 'gs': S('gs', 4), 'ps': S('ps', 5)}, {'vs': S('vs', 6), 'ps': S('ps', 7)}]),
    'Data/mesh.bnsh': bnsh([{'ts': N2('ts', 10), 'ms': N2('ms', 11), 'ps': N2('ps', 12)}, {'ms': N2('ms', 13), 'ps': N2('ps', 14)}, {'ms': N2('ms', 15)}]),
    'Data/single_vs.glslc': glslc([S('vs', 20)]),
    'Data/single_vs2.glslc': glslc([S('vs', 21)]),
    'Data/single_ps.glslc': glslc([S('ps', 22)]),
})

# ---- nested zstd and EMZ members, NSGZ records, DMPA ------------------------------------------------------------------------------------------------
def emz(raw):
    c = zlib.compressobj(9, zlib.DEFLATED, -15); s = c.compress(raw) + c.flush()
    return b'#EMZ' + u32(1) + u32(len(raw)) + u32(16) + s
def nsgz(b):
    z = gzip.compress(b, mtime=0)
    return b'NSGZ    ' + u64(len(z)) + z
ba, bb, bc, bd = (bnsh([{'vs': S('vs', s), 'ps': S('ps', s + 1)}]) for s in (30, 32, 34, 36))
be = bnsh([{'cs': S('cs', 38)}])
make_game('sync34-blob', {
    'Data/z.sarc': sarc([('a.bnsh.zs', zstd.compress(ba)), ('two.bin', zstd.compress(bb[:0x200]) + zstd.compress(bb[0x200:])), ('c.emz', emz(bc))]),
    'Data/trail.sarc': sarc([('t.zs', zstd.compress(bd) + b'\0\0\0\0')]),
    'Data/x.emz': emz(be),
    'Data/badoff.emz': b'#EMZ' + u32(1) + u32(100) + u32(4) + bytes(20),
    'Data/n.hspk': b'HSPK' + bytes(12) + nsgz(bnsh([{'vs': S('vs', 40), 'ps': S('ps', 41)}])) + bytes(8) + nsgz(bnsh([{'cs': S('cs', 42)}])),
    'Data/cut.hspk': b'HSPK' + bytes(12) + b'NSGZ    ' + u64(0x1000) + bytes(16),
    'Data/m.wimdo': b'DMPA' + clean(Rng(3).bytes(60)) + glslc([S('vs', 44), S('ps', 45)]) + clean(Rng(4).bytes(40)),
}, main_extra=b'NSGZ    ' + u64(5) + b'abc' + bytes(5) + nsgz(bnsh([{'ps': S('ps', 46)}])))

# ---- DrinkBox SHADERS --------------------------------------------------------------------------------------------------------------------------------
def dbx(entries, overlap=False):
    """entries: [(name, entry, kind 0 vs / 1 ps, (ctl, code), uniforms)]"""
    strtab = bytearray(); data = bytearray(); unis = bytearray(); table = bytearray(); ucount = 0
    for i, (name, entry, kind, (ctl, code), nu) in enumerate(entries):
        no = len(strtab); strtab += name.encode() + b'\0'; eo = len(strtab); strtab += entry.encode() + b'\0'
        us = ucount; ucount += nu; unis += clean(Rng(50 + i).bytes(127 * nu))
        data += bytes(-len(data) % 16)
        do = len(data) if not (overlap and i == 1) else 0
        blob = struct.pack('<5I', len(code), len(ctl), nu, 0x40, 0) + clean(Rng(60 + i).bytes(127 * nu)) + code + ctl
        if not (overlap and i == 1): data += blob
        table += struct.pack('<6IBI', no, eo, us, nu, do, len(blob), kind, 100 + i)
    return b'SHADERS\0' + b'\x01' + u32(len(strtab)) + bytes(strtab) + u32(ucount) + bytes(unis) + u32(len(data)) + bytes(data) + u32(len(entries)) + bytes(table)
de = [('water.fx', 'mainVS', 0, S('vs', 70), 2), ('water.fx', 'mainPS', 1, S('ps', 71), 0), ('ui.fx', 'vs', 0, S('vs', 72), 1)]
make_game('sync34-dbx', {
    'Data/shaders.dat.nx': dbx(de),
    'Data/bad.dat.nx': dbx(de, overlap=True),
    'Data/k.dat.nx': dbx([('x', 'y', 1, S('vs', 73), 0)]),
})

# ---- VFS2 ----------------------------------------------------------------------------------------------------------------------------------------------
def vfs2(dirs, files, names=True):
    """dirs: [(name, parent)]; files: [(name, dir, mode, payload)]"""
    d = bytearray(b'VFS2') + u32(len(dirs))
    for i, (_, parent) in enumerate(dirs): d += struct.pack('<IIiII', 0x1000 + i, i, parent, 0, 0)
    d += u32(len(files))
    blobs, off = [], 0
    for i, (_, di, mode, b) in enumerate(files):
        if mode == 1: b = bytes(x ^ 0xff for x in b)
        elif mode == 2: b = u32(len(b)) + zlib.compress(b)
        blobs.append(b); d += struct.pack('<6I', 0x2000 + i, i, mode, di, off, len(b)); off += len(b)
    names_at = len(d) + 4 + off if names else 0
    d += u32(names_at) + b''.join(blobs)
    if names:
        d += u32(len(files)) + b''.join(u32(len(n.encode())) + n.encode() for n, _, _, _ in files)
        d += u32(len(dirs)) + b''.join(u32(len(n.encode())) + n.encode() for n, _ in dirs)
    return bytes(d)
g1, g2, g3, g4 = glslc([S('vs', 80), S('ps', 81)]), glslc([S('cs', 82)]), glslc([S('ps', 83)]), glslc([S('vs', 84)])
make_game('sync34-vfs2', {
    'data.vfs': vfs2([('', -1), ('shaders', 0), ('nx', 1)], [('a.glslc', 2, 0, g1), ('b.glslc', 2, 1, g2), ('c.glslc', 1, 2, g3), ('tex.dds', 0, 0, clean(Rng(5).bytes(300))), ('z.bin', 0, 2, b'hello' * 20)]),
    'Data/plain.vfs': vfs2([('', -1)], [('d', 0, 2, g4)], names=False),
    'Data/mode.vfs': vfs2([('', -1)], [('e', 0, 3, g4)]),
})

# ---- Unreal Engine 3: wide chunks, control-first records, XCOM 2's shared buffers ----------------------------------------------------------------
UE3 = bytes.fromhex('c1832a9e')
def ue3_rec(st, seed):
    ctl, code = program(st, seed)
    return struct.pack('<III', 8 + len(code) + len(ctl), len(code), len(ctl)) + code + ctl
def ue3pkg(body, bs=0x1000, wide=False, prefix=None, bad=False):
    """a package whose body is one chunk of blocks, the even ones zlib (when smaller), the odd ones stored; bad: the first block's raw size one short"""
    nb = (len(body) + bs - 1) // bs; rows, blocks = [], b''
    for i in range(nb):
        raw = body[i * bs:(i + 1) * bs]; z = zlib.compress(raw, 9) if i % 2 == 0 else raw
        if len(z) >= len(raw): z = raw
        rows.append((len(z), len(raw) - (1 if bad and i == 0 else 0))); blocks += z
    if wide: chunk = UE3 + bytes(4) + struct.pack('<QQQ', bs, len(blocks), len(body)) + b''.join(struct.pack('<QQ', c, u) for c, u in rows) + blocks
    else: chunk = UE3 + struct.pack('<III', bs, len(blocks), len(body)) + b''.join(struct.pack('<II', c, u) for c, u in rows) + blocks
    return (prefix if prefix is not None else UE3 + struct.pack('<H', 0x360) + clean(Rng(5).bytes(60))) + chunk
def mk11(st, seed, extra=0x30):
    ctl, code = program(st, seed)
    nc = len(ctl) + extra
    return struct.pack('<IIII', nc, len(code), 0, nc) + ctl + clean(Rng(seed).bytes(extra)) + code
body = clean(Rng(6).bytes(100)) + b''.join(ue3_rec(st, 90 + i) for i, st in enumerate(['vs', 'ps', 'vs', 'ps', 'cs'])) + clean(Rng(7).bytes(200))
# XCOM 2: UniShaderBuffer-NX.upk (its export: three arrays, control / code / reflection) and the UNIS records of the sibling GlobalShaderCache-NX.bin
xs = [program('vs', 110), program('ps', 111), program('vs', 112)]
controls, codes, refl, recs = bytearray(), bytearray(), clean(Rng(8).bytes(48)), bytearray()
for ctl, code in xs:
    codes += bytes(-len(codes) % 0x100); k = len(codes); codes += code
    controls += bytes(-len(controls) % 8); c = len(controls); controls += ctl
    recs += clean(Rng(9 + k).bytes(12)) + struct.pack('<9I', 0x30, int.from_bytes(b'UNIS', 'little'), 1, len(code), k, len(ctl), c, 0x10, 0) + clean(Rng(10 + k).bytes(0x10))
recs += struct.pack('<9I', 0x30, int.from_bytes(b'UNIS', 'little'), 1, len(xs[0][1]), 0, len(xs[0][0]), 0, 0x10, 0) + bytes(0x10)   # the first record again: once
prefix = UE3 + struct.pack('<HH', 0x360, 0) + u32(0x40) + b'\x10\0\0\0UniShaderBuffer\0' + bytes(0x40 - 12 - 20)
export = bytes(0x30) + u32(len(controls)) + bytes(controls) + u32(len(codes)) + bytes(codes) + u32(len(refl)) + refl
make_game('sync34-ue3', {
    'Data/wide.upk': ue3pkg(body, wide=True),
    'Data/narrow.upk': ue3pkg(body),
    'Data/bad.upk': ue3pkg(body, bad=True),
    'Data/GlobalShaderCache-MK.bin': b'BMSG' + bytes(12) + mk11('vs', 100) + bytes(8) + mk11('ps', 101, extra=0) + bytes(16),
    'Data/X/UniShaderBuffer-NX.upk': ue3pkg(export, bs=0x400, prefix=prefix),
    'Data/X/GlobalShaderCache-NX.bin': b'XCSH' + bytes(28) + bytes(recs) + bytes(32),
    'Data/Y/UniShaderBuffer-NX.upk': ue3pkg(export, bs=0x400, prefix=prefix),
})

# ---- shadercache.nx ------------------------------------------------------------------------------------------------------------------------------------
def nx_records(seeds, sts):
    s = bytearray(clean(Rng(11).bytes(40)))
    for seed, st in zip(seeds, sts):
        ctl, code = program(st, seed)
        own = 0x880 + 0x10 * (seed % 3)
        s += struct.pack('<IIII', own, len(code), 0, 0) + code + ctl + clean(Rng(seed).bytes(own - 0x880))
    return bytes(s + clean(Rng(12).bytes(30)))
def shadercache(stream, ver, word, bs=0x500):
    parts = [stream[i:i + bs] for i in range(0, len(stream), bs)]
    d = bytearray(u32(ver) + u32(len(parts)))
    for p in parts:
        z = zlib.compress(p, 9); d += u32(len(z)) + (u32(len(p)) if word == 8 else b'') + z
    return bytes(d)
make_game('sync34-shadercache', {
    'Data/shadercache.nx': shadercache(nx_records(range(120, 126), ['vs', 'ps'] * 3), 13, 4),
    'Data/startupshadercache.nx': shadercache(nx_records(range(130, 133), ['ps', 'vs', 'ps']), 28, 8, bs=0x700),
    'Data/empty.nx': shadercache(clean(Rng(13).bytes(3000)), 13, 4),
})

# ---- MonoGame MGFX version 10, raw-DEFLATE .zxnb -----------------------------------------------------------------------------------------------------
def s7(s):   # .NET's BinaryWriter string
    b = s.encode(); n = len(b); out = bytearray()
    while True:
        if n < 0x80: out.append(n); break
        out.append(n & 0x7f | 0x80); n >>= 7
    return bytes(out) + b
def mgfx10(shaders):
    """an MGFX version 10 effect: i32 counts and indices, one pass per vertex / pixel pair, a trailing signature"""
    i32 = lambda v: struct.pack('<i', v)
    d = bytearray(b'MGFX' + bytes([10, 0]) + u32(0x1234))
    d += i32(1) + s7('cb0') + struct.pack('<H', 16) + i32(1) + struct.pack('<ih', 0, 0)   # one constant buffer, one parameter binding
    d += i32(len(shaders))
    for vs, (ctl, code) in shaders:
        bc = u32(len(ctl)) + ctl + u32(len(code)) + code
        d += bytes([vs]) + u32(len(bc)) + bc + bytes([0]) + bytes([0]) + bytes([0])
    d += i32(1) + bytes([0, 3]) + s7('p0') + s7('') + i32(0) + bytes([1, 4]) + i32(0) + i32(0) + bytes(16)   # one float4 parameter
    d += i32(1) + s7('t0') + i32(0) + i32(1) + s7('p0') + i32(0) + i32(0) + i32(1) + bytes([0, 0, 0])   # one technique, one pass: shaders 0 and 1
    return bytes(d + b'MGFX')
def xnb(readers, payload, kind=b's'):
    body = s7_count(len(readers)) + b''.join(s7(r) + struct.pack('<i', 0) for r in readers) + b'\0\x01' + payload
    return b'XNB' + kind + bytes([5, 0]) + u32(10 + len(body)) + body
def s7_count(n): return s7('x' * 0)[:0] + bytes([n])
def deflate(b):
    c = zlib.compressobj(9, zlib.DEFLATED, -15); return c.compress(b) + c.flush()
eff = mgfx10([(0, S('ps', 140)), (1, S('vs', 141))])
eff2 = mgfx10([(0, S('ps', 142)), (1, S('vs', 143))])
make_game('sync34-mgfx', {
    'Content/Shaders/a.zxnb': deflate(xnb(['Microsoft.Xna.Framework.Content.EffectReader, MonoGame.Framework'], u32(len(eff)) + eff)),
    'Content/tex.zxnb': deflate(xnb(['Microsoft.Xna.Framework.Content.Texture2DReader'], clean(Rng(14).bytes(500)))),
    'Content/raw.zxnb': clean(Rng(15).bytes(64)),
    'Content/b.xnb': xnb(['Microsoft.Xna.Framework.Content.EffectReader'], u32(len(eff2)) + eff2),
    'Content/cut.zxnb': deflate(xnb(['Microsoft.Xna.Framework.Content.EffectReader'], u32(len(eff)) + eff))[:200],
})

# ---- Anvil / Scimitar forges -------------------------------------------------------------------------------------------------------------------------
BLOCK = bytes.fromhex('33aafb5799fa0410')
lzo = ctypes.CDLL(ctypes.util.find_library('lzo2') or '/opt/homebrew/lib/liblzo2.dylib')
def lzo1x(raw):
    dst = ctypes.create_string_buffer(len(raw) + len(raw) // 16 + 64 + 3); n = ctypes.c_size_t(len(dst)); wrk = ctypes.create_string_buffer(1 << 18)
    rc = lzo.lzo1x_1_compress(raw, ctypes.c_size_t(len(raw)), dst, ctypes.byref(n), wrk)
    assert rc == 0, rc
    return dst.raw[:n.value]
def scimitar_block(raw, typ, chunk=0x400, compress=None):
    parts = [raw[i:i + chunk] for i in range(0, len(raw), chunk)]
    stored = [compress(p) if compress and len(compress(p)) < len(p) else p for p in parts]
    h = BLOCK + struct.pack('<HBHHH', 1, typ, 0x8000, 0x8000, len(parts)) + b''.join(struct.pack('<HH', len(p), len(s)) for p, s in zip(parts, stored))
    return h + b''.join(u32(0) + s for s in stored)
def anvil_container(raw, chunk=0x400, oodle_at=None):
    parts = [raw[i:i + chunk] for i in range(0, len(raw), chunk)]
    rows = [(len(p), len(p) - 1 if i == oodle_at else len(p)) for i, p in enumerate(parts)]
    h = BLOCK + struct.pack('<HBI', 1, 0, chunk) + u32(len(parts)) + b''.join(struct.pack('<II', r, s) for r, s in rows)
    return h + b''.join(u32(0) + p[:s] for p, (r, s) in zip(parts, rows))
def gpucode(st, seed):
    ctl, code = program(st, seed)
    return b'GPUCODEONLY\0' + u32(len(code)) + code + u32(len(ctl)) + ctl
def scimitar_forge(ver, entries):
    """entries: [(name, data)]; v27: 20-byte rows {u64 offset, u64 ID, u32 size}, 0xc0-byte names, first table at data header +0x24; v25 / v31: 16-byte rows, sizes without the 0x1b8 header"""
    lzo27 = ver == 27
    d = bytearray(b'scimitar\0' + u32(ver) + struct.pack('<q', 0) + bytes(11))
    datas = []
    for nm, b in entries:
        d += bytes(-len(d) % 16); off = len(d); d += b; datas.append((off, len(b), nm))
    hdr = len(d); tab_off = 0x24 if lzo27 else 0x20
    d += bytes(tab_off + 8); struct.pack_into('<I', d, hdr, len(entries))
    tab = len(d); d += bytes(0x30); struct.pack_into('<q', d, hdr + tab_off, tab)
    idx = len(d)
    for i, (off, n, nm) in enumerate(datas): d += struct.pack('<QQI', off, 0x500 + i, n) if lzo27 else struct.pack('<qII', off, 0x500 + i, n - 0x1b8)
    names = len(d); stride = 0xc0 if lzo27 else 0xbc
    for off, n, nm in datas:
        r = bytearray(stride); r[0x2c:0x2c + len(nm)] = nm.encode(); d += r
    struct.pack_into('<IIqqIIqq', d, tab, len(entries), 0, idx, -1, 0, len(entries) - 1, names, 0)
    struct.pack_into('<q', d, 13, hdr)
    return bytes(d)
def anvil_forge(entries):
    """entries: [(file ID, data)]: chained index headers, 20-byte rows {u64 offset, u64 ID, u32 size}"""
    d = bytearray(b'scimitar\0' + u32(28) + u64(0) + bytes(11)); rows = []
    for fid, b in entries:
        d += bytes(-len(d) % 16); off = len(d); d += b; rows.append((off, fid, len(b)))
    hdr = len(d); d += bytes(0x2c); struct.pack_into('<I', d, hdr, len(entries))
    ih = len(d); d += bytes(0x18); struct.pack_into('<Q', d, hdr + 0x24, ih)
    tab = len(d); d += b''.join(struct.pack('<QQI', *r) for r in rows)
    struct.pack_into('<IIQQ', d, ih, len(rows), 0, tab, 0xffffffffffffffff)
    struct.pack_into('<Q', d, 13, hdr)
    return bytes(d)
pairs27 = bnsh([{'vs': S('vs', 150), 'ps': S('ps', 151)}])
singles27 = bnsh([{'vs': S('vs', 152)}]) + bytes(16) + bnsh([{'ps': S('ps', 153)}])
nv31 = b''.join(program('vs', 160)) + b''.join(program('ps', 161)) + clean(Rng(16).bytes(64)) + program('vs', 162)[0][:0x880] + clean(Rng(17).bytes(40))
make_game('sync34-forge', {
    'DataPC/a.forge': scimitar_forge(27, [('MaterialTemplate_A', scimitar_block(pairs27, 0, compress=lzo1x)), ('MaterialTemplate_B', clean(Rng(18).bytes(20)) + scimitar_block(singles27, 0, chunk=0x300, compress=lzo1x))]),
    'DataPC/b.forge': anvil_forge([(0x77, anvil_container(clean(Rng(19).bytes(40)) + gpucode('vs', 170) + gpucode('ps', 171)) + anvil_container(gpucode('cs', 172))), (0x78, anvil_container(clean(Rng(20).bytes(300))))]),
    'DataPC/c.forge': anvil_forge([(0x79, anvil_container(gpucode('vs', 173), oodle_at=0))]),
    'DataPC/d.forge': scimitar_forge(31, [('Mat_31', bytes(0x1b8) + scimitar_block(nv31, 4, chunk=0x800))]),
    'DataPC/e.forge': b'scimitar\0' + u32(30) + bytes(16),
    'DataPC/ShaderDataNVN.bin': gpucode('vs', 174) + gpucode('ps', 175),
})

# ---- main: unaligned control sections, The Ezio Collection's form (48781edc) -------------------------------------------------------------------------
def headerless_cs(n):
    """a headerless compute program: scheduling words with a zero top bit, an EXIT in an instruction slot"""
    g = struct.pack('<QQQQ', 0x001f8000fc0007e0, 0xe30000000007000f, 0x5c98078000870001, 0x50b0000000070f00)
    return (g * (n // 32 + 1))[:n]
ec, ek = program('vs', 180)
pc, pk = program('ps', 181)
cc = bytearray(program('cs', 182)[0]); kcs = headerless_cs(0x100); struct.pack_into('<I', cc, 0x704, len(kcs)); struct.pack_into('<I', cc, 0x700, 0)
main_raw = b'\x01' + ec + ek + b'\x02\x03' + bytes(pc) + pk + b'\x05' + bytes(cc) + kcs + bytes(3) + clean(Rng(21).bytes(32))
make_game('sync34-raw', {'Data/x.bin': clean(Rng(22).bytes(64))}, main_extra=main_raw, mod0=True)
