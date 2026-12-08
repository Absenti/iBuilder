#!/usr/bin/env python3
"""Writes tests/data/games/sync153-* (and tests/data/games-err/err153-*): synthetic games for what nxnative 2b67b381 (NX2Apple v1.5.3) added to shader_split.py, split by the UPSTREAM
engine's own `shader_split.py` (its command line, J=2), every byte made here; `expected.json` as tools/gen_sync34.py writes it (a split that ends in an error: `{"error": text}`, tests/rebase.rs).

New readers: RenderDragon materials, PAK2 (raw and zlib entries, raw and zlib RSC0 bodies), BSA v105 .fxp packs (plain and LZ4 members; vertex / pixel and compute groups), PPKG v2 .PFX
effects (raw and LZ4), RDHS NVN2 material (v10) and static (v8) caches and an RDAR .archive, .DATNX (raw members, a non-shader member with a stray control magic), Visual Concepts stores
(a `0A` index, numbered stores, entries in main), BL's Data/Shaders/Shader.dat (its XOR tables in main) and Spelunky 2's archive in main. Changed: Tomodachi Life's 0x28-byte records in
main, compact UE3 records, KTGL .ZL_, PACx405, big-endian SARC, agl's .sharcfb, Double Eleven's stored-0 raw pack members, NVN2 pixel shaders in the single-stage cover.

  PYTHONDONTWRITEBYTECODE=1 DM_YAZ0_NATIVE=0 <python 3.14 with lz4> -I tools/gen_sync153.py <upstream tree (the folder that holds dm/)> <crate folder>
"""
import hashlib, io, json, os, shutil, struct, subprocess, sys, tempfile, zipfile, zlib
from compression import zstd
import lz4.block, lz4.frame

engine, crate = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
out_root, err_root = crate + '/tests/data/games', crate + '/tests/data/games-err'
GAME = '0100TESTTEST0000'
GAME_TSV = f'title_id\t{GAME}\nshader_groups\t/Data/=data /Content/=content /DataPC/=forge\nshader_note\tsynthetic game\n'
PORT_LINE2 = '# column 5 records where each key first appears, a copy in the game before one in an add-on; no PC shader pairing supplied\n'
CTL, GFX, CS, GLSLC = bytes.fromhex('34127698'), bytes.fromhex('78563412'), bytes.fromhex('79563412'), bytes.fromhex('91688619')
SPH = {'vs': 1, 'hs': 2, 'ds': 3, 'gs': 4, 'ps': 5}
STAGES = ['vs', 'hs', 'ds', 'gs', 'ps', 'cs']
u16, u32, u64 = (lambda v: struct.pack('<H', v)), (lambda v: struct.pack('<I', v)), (lambda v: struct.pack('<Q', v))
def sha(b): return hashlib.sha256(b).hexdigest()


class Rng:   # xorshift64*, so the bytes do not depend on Python's random module
    def __init__(self, s): self.s = s or 1
    def u64(self):
        x = self.s; x ^= x >> 12; x ^= (x << 25) & (2**64 - 1); x ^= x >> 27; self.s = x
        return (x * 0x2545F4914F6CDD1D) & (2**64 - 1)
    def bytes(self, n): return bytes(self.u64() >> 56 for _ in range(n))


MAGICS = (CTL, GLSLC, GFX, CS, b'\x28\xb5\x2f\xfd', b'BTCD', b'BNSH', b'BAHS', b'MGFX', b'HNSH', b'SLCT', b'NVNsh', b'Ninty', b'NXVS', b'NXFS', b'NXCS', b'NXGS', b'NXHS', b'NXDS',
          b'ZCTT', b'RAHS', b'Yaz0', b'SARC', b'PACx', b'NSGZ', b'UNIS', b'GPUC', b'#EMZ', b'VFS2', b'SHAD', b'HSPK', b'DMPA', b'HCPS', b'xbc1', b'scim', b'\x33\xaa\xfb\x57', b'\xc1\x83\x2a\x9e', b'BMSG',
          b'VSH\x05', b'FSH\x05', b'RSC0', b'PK\x03\x04', b'RDHS', b'spel2', b'\0\0\0\0\0\0')


def clean(b):   # no magic a reader looks for inside random bytes (nor six zero bytes, which a compact UE3 record starts with)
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
    """A BNSH at 0: variations = [{stage: (ctl, code)}]"""
    d = bytearray(0x100); d[0:8] = b'BNSH\0\0\0\0'; d[0x60:0x64] = b'grsc'
    pvar = 0x100; d[0x7c:0x80] = u32(len(variations)); d[0x80:0x88] = u64(pvar)
    d += bytes(0x40 * len(variations))
    for v, stages in enumerate(variations):
        prog = len(d); d += bytes(0x50)
        d[pvar + 0x40 * v + 0x10:pvar + 0x40 * v + 0x18] = u64(prog)
        for st, (ctl, code) in stages.items():
            slot = 8 + 8 * STAGES.index(st)
            sc = len(d); d += bytes(0x20)
            pctl = len(d); d += ctl
            pcode = len(d); d += code
            d[sc + 8:sc + 0x20] = struct.pack('<QQII', pctl, pcode, len(code), len(ctl))
            d[prog + slot:prog + slot + 8] = u64(sc)
        d += bytes(-len(d) % 16)
    d[0x1c:0x20] = u32(len(d))
    return bytes(d)


def sarc(members, be=False):
    """a SARC (hashless node ids, named nodes, 4-aligned data); be: the big-endian form (byte-order mark FE FF), its header, tables and node ids big-endian"""
    o = '>' if be else '<'
    n = len(members)
    names = b''; offs = []
    for nm, _ in members:
        offs.append(len(names) // 4); b = nm.encode() + b'\0'; b += bytes((-len(b)) % 4); names += b
    sfat = b'SFAT' + struct.pack(o + 'HHI', 12, n, 0x65)
    data, ents = b'', b''
    for i, (nm, m) in enumerate(members):
        data += bytes((-len(data)) % 4); st = len(data); data += m
        ents += struct.pack(o + 'IIII', i, 0x01000000 | offs[i], st, st + len(m))
    sfnt = b'SFNT' + struct.pack(o + 'HH', 8, 0) + names
    doff = 0x14 + len(sfat) + len(ents) + len(sfnt); doff += (-doff) % 4
    body = b'SARC' + struct.pack(o + 'H', 0x14) + (b'\xfe\xff' if be else b'\xff\xfe') + struct.pack(o + 'II', doff + len(data), doff) + struct.pack(o + 'I', 0x100) + sfat + ents + sfnt
    return body + bytes(doff - len(body)) + data


def nso(text):
    h = bytearray(0x100); h[:4] = b'NSO0'
    end = (len(text) + 0xfff) & ~0xfff
    for i, (fo, mo, sz) in enumerate([(0x100, 0, len(text)), (0x100 + len(text), end, 0), (0x100 + len(text), end, 0)]):
        h[0x10 + 0x10 * i:0x1c + 0x10 * i] = struct.pack('<III', fo, mo, sz)
    return bytes(h) + text


MAIN_EXTRA = 0x1000   # main_extra's offset in the image
def make_game(name, files, main_extra=b'', rela=None, main_text=None):
    """rela: [(slot, target)] image offsets, R_AARCH64_RELATIVE entries of the module's RELA table (a MOD0 at 8, its dynamic section at 0x20, the table at 0x100); main_text: the whole image"""
    err = name.startswith('err')
    g = f'{err_root if err else out_root}/{name}'; shutil.rmtree(g, ignore_errors=True); os.makedirs(g + '/RomFS')
    for p, b in files.items():
        os.makedirs(os.path.dirname(f'{g}/RomFS/{p}'), exist_ok=True); open(f'{g}/RomFS/{p}', 'wb').write(b)
    if main_text is None:
        text = Rng(9).bytes(0x1000) + bytes(main_extra) + Rng(10).bytes(0x200)
        head = bytearray(clean(text[:0x1000]))
        if rela is not None:
            head[4:8] = u32(8); head[8:12] = b'MOD0'; head[12:16] = struct.pack('<i', 0x18)
            head[0x20:0x50] = struct.pack('<qQqQqQ', 7, 0x100, 8, 24 * len(rela), 0, 0)
            for i, (slot, target) in enumerate(rela): head[0x100 + 24 * i:0x118 + 24 * i] = struct.pack('<QQq', slot, 0x403, target)
        main_text = bytes(head) + bytes(main_extra) + clean(text[0x1000 + len(main_extra):])
    open(g + '/main', 'wb').write(nso(main_text))
    os.makedirs(f'{g}/profile/{GAME}'); open(f'{g}/profile/{GAME}/game.tsv', 'w').write(GAME_TSV)
    work = tempfile.mkdtemp(); os.makedirs(work + '/tables')
    tables = ['shader_map.tsv', 'shader_facts.tsv', 'shader_pairs.tsv', 'pso_pairs.tsv']
    env = dict(os.environ, DM_GAMES_DIR=g + '/profile', DM_GAMES_FIRST='1', DM_GAME=GAME, J='2', PYTHONDONTWRITEBYTECODE='1')
    env.pop('DM_OODLE_HOST', None); env.pop('DM_OODLE_MODULES', None)
    p = subprocess.run([sys.executable, '-I', engine + '/dm/gfx/tools/shader_split.py', g + '/RomFS', g + '/main', work + '/pkg'] + [f'{work}/tables/{t}' for t in tables],
                       env=env, capture_output=True, text=True)
    if err:
        last = p.stderr.strip().splitlines()[-1] if p.stderr.strip() else ''
        if not p.returncode or not last.startswith('[RED] '): sys.exit(f'{name}: the Python split did not end in a red line ({p.returncode}): {p.stdout[-2000:]} {p.stderr[-2000:]}')
        json.dump({'error': last.replace(g + '/RomFS', '@ROMFS@')}, open(g + '/expected.json', 'w'), indent=1, sort_keys=True)
        shutil.rmtree(work); print(name, 'error:', last); return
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
def deflate(b):
    c = zlib.compressobj(9, zlib.DEFLATED, -15); return c.compress(b) + c.flush()


# ---- RenderDragon, PAK2, BSA / FXP, PPKG / PFX, RDHS NVN2, RDAR ----------------------------------------------------------------------------------------
def renderdragon(variations, seed):
    """a RenderDragon material: the u64 0x0A11DA1A, then size-prefixed bgfx v5 entries ('VSH\\x05' / 'FSH\\x05', the I/O hash, reflection, u32 control and code lengths, the control
    section, the code area); variations: [(vs (ctl, code), ps (ctl, code))], each pair sharing an I/O hash"""
    d = bytearray(u64(0x0A11DA1A)) + clean(Rng(seed).bytes(20))
    for i, pair in enumerate(variations):
        io_hash = clean(Rng(seed + 100 + i).bytes(4))
        for tag, (ctl, code) in zip((b'VSH\x05', b'FSH\x05'), pair):
            body = tag + io_hash + clean(Rng(seed + 200 + len(d)).bytes(30 + len(d) % 7)) + u32(len(ctl)) + u32(len(code)) + ctl + code
            d += u32(len(body)) + body
        d += clean(Rng(seed + 300 + i).bytes(6))   # a fragment of another entry kind between the pairs
    return bytes(d)

def rsc0(body, compress):
    sb = zlib.compress(body, 9) if compress else body
    return b'RSC0' + struct.pack('<III', len(sb), len(body), 1 if compress else 0) + clean(Rng(len(body)).bytes(16)) + sb

def pak2(entries):
    """Super Evil Megacorp PAK2 v1.1: entries [(resource bytes, zlib the entry)], 16-aligned after the 0x28-byte header; the tail index of 32-byte rows"""
    d = bytearray(b'PAK2' + struct.pack('<HHI4xQ', 1, 1, len(entries), 0)) + bytes(0x28 - 0x18)
    rows = []
    for i, (res, z) in enumerate(entries):
        stored = zlib.compress(res, 9) if z else res
        padded = (len(stored) + 15) & ~15
        rows.append(struct.pack('<Q4IQ', 0x1234567800 + i, len(d), len(stored), padded, len(res), 1 << 56 if z else 0))
        d += stored + bytes(padded - len(stored))
    struct.pack_into('<Q', d, 0x10, len(d))
    return bytes(d) + b''.join(rows)

FXP_RECORD = 0x11223344
def fxp(groups):
    """Creation Engine shader pack: groups ('vsps', [vs (ctl, code)], [ps (ctl, code)]) or ('cs', [(ctl, code)])"""
    d = bytearray()
    def rec(st, ctl, code):
        body = struct.pack('<4I', 16, len(ctl), 16 + len(ctl), len(code)) + ctl + code
        return u32(FXP_RECORD) + u32(len(body)) + clean(Rng(len(d) + 7).bytes({'vs': 0x28, 'ps': 0x50, 'cs': 0x30}[st] - 8)) + body
    for g in groups:
        if g[0] == 'cs':
            d += u32(len(g[1]))
            for ctl, code in g[1]: d += rec('cs', ctl, code)
        else:
            d += u32(len(g[1])) + u32(len(g[2]))
            for ctl, code in g[1]: d += rec('vs', ctl, code)
            for ctl, code in g[2]: d += rec('ps', ctl, code)
    return bytes(d)

def bsa(folders):
    """BSA v105 (directory and file names, flags 3): folders [(name, [(file name, bytes, lz4)])]; an LZ4 member is u32 length + one LZ4 frame, its size's bit 30 set"""
    nd, nf = len(folders), sum(len(fs) for _, fs in folders)
    dirs_size = sum(len(n) + 1 for n, _ in folders)
    names = b''.join(fn.encode() + b'\0' for _, fs in folders for fn, _, _ in fs)
    index = 36; dirs_end = index + 24 * nd
    names_at = dirs_end + nd + dirs_size + 16 * nf
    data_at = names_at + len(names)
    blocks, dirrecs, data = bytearray(), bytearray(), bytearray()
    for i, (name, fs) in enumerate(folders):
        folder = dirs_end + len(blocks)
        dirrecs += struct.pack('<QI4xQ', 0x0abc0000 + i, len(fs), folder + len(names))
        blocks += bytes([len(name) + 1]) + name.encode() + b'\0'
        for j, (fn, b, z) in enumerate(fs):
            body = u32(len(b)) + lz4.frame.compress(b) if z else b
            blocks += struct.pack('<QII', 0x0def0000 + 16 * i + j, len(body) | (1 << 30 if z else 0), data_at + len(data))
            data += body
    hdr = b'BSA\0' + struct.pack('<8I', 105, index, 3, nd, nf, dirs_size, len(names), 0)
    return hdr + bytes(dirrecs) + bytes(blocks) + names + bytes(data)

def pfx(stages, seed):
    d = bytearray(b'UNDEFINDENDI') + clean(Rng(seed).bytes(40))
    for ctl, code in stages: d += code + ctl + clean(Rng(seed + len(d)).bytes(12))
    return bytes(d)

def ppkg(members):
    """PPKG version 2: members [(name, bytes, codec 0 raw / 2 LZ4 frame)], each 'PKGB' + its stored bytes after the index"""
    index = bytearray(); blobs = bytearray()
    hdr = 0x30 + sum(4 + len(n) + 80 for n, _, _ in members)
    for i, (name, b, codec) in enumerate(members):
        stored = lz4.frame.compress(b) if codec == 2 else b
        off = hdr + len(blobs); blobs += b'PKGB' + stored
        e = bytearray(clean(Rng(50 + i).bytes(80))); struct.pack_into('<Q8xQQI', e, 4, off, len(stored), len(b), codec)
        index += u32(len(name)) + name.encode() + e
    return b'PPKG\x02\0\0\0' + struct.pack('<II', len(members), len(index)) + bytes(0x30 - 16) + bytes(index) + bytes(blobs)

def rdhs_record(st, seed, key_size, shader=None):
    ctl, code = shader or nvn2(st, seed)
    entries = 3 + seed % 4
    desc = bytearray(clean(Rng(seed).bytes(0x30))); struct.pack_into('<II', desc, 8, len(code), len(ctl)); struct.pack_into('<I', desc, 0x2c, entries)
    payload = bytes(desc) + code + ctl + clean(Rng(seed + 1).bytes(3 * entries))
    return clean(Rng(seed + 2).bytes(key_size)) + u32(len(payload)) + payload

def rdhs_material(sts, seed):
    recs = b''.join(rdhs_record(st, seed + i, 16) for i, st in enumerate(sts))
    footer = bytearray(48); struct.pack_into('<Q', footer, 8, len(recs)); footer[40:48] = b'RDHS' + u32(10)
    return recs + clean(Rng(seed).bytes(90)) + bytes(footer)

def rdhs_static(sts, seed, shaders=None):
    recs = b''.join(rdhs_record(st, seed + i, 8, shaders and shaders[i]) for i, st in enumerate(sts))
    footer = bytearray(32); struct.pack_into('<I', footer, 4, len(sts)); footer[16:24] = b'RDHS' + u32(8)
    return clean(Rng(seed).bytes(0x150)) + recs + bytes(footer)

g1 = glslc([S('vs', 10), S('ps', 11)])
make_game('sync153-packs', {
    'Data/mat/Actor.material.bin': renderdragon([(S('vs', 1), S('ps', 2)), (S('vs', 3), S('ps', 4))], 1),
    'Data/mat/bad.material.bin': renderdragon([(S('vs', 5), S('ps', 6)), (S('vs', 7), S('vs', 8))], 2),
    'Data/overhead.pak2': pak2([(rsc0(g1, False), False), (clean(Rng(3).bytes(200)), False), (rsc0(glslc([S('ps', 12)]), False), True),
                                (rsc0(glslc([S('vs', 13)]), True), False), (rsc0(glslc([S('cs', 14)]), True), True), (rsc0(clean(Rng(4).bytes(300)), False), True)]),
    'Data/Skyrim - Shaders.bsa': bsa([('shaders\\fx', [('a.fxp', fxp([('vsps', [S('vs', 20), S('vs', 21)], [S('ps', 22)]), ('cs', [S('cs', 23)])]), False),
                                                       ('readme.txt', clean(Rng(5).bytes(50)), False)]),
                                      ('shaders\\lz', [('b.FXP', fxp([('vsps', [S('vs', 24)], [S('ps', 25), S('ps', 26)])]), True)])]),
    'Data/WRC.ppkg': ppkg([('TEX\\a.dds', clean(Rng(6).bytes(120)), 0), ('SHADERS\\water.PFX', pfx([S('vs', 30), S('ps', 31)], 30), 0),
                           ('SHADERS\\car.pfx', pfx([S('vs', 32), S('ps', 33), S('cs', 34)], 32), 2)]),
    'Data/rdhs/materials.cache': rdhs_material(['vs', 'ps', 'cs', 'ps'], 40),
    'Data/rdhs/static.cache': rdhs_static(['vs', 'ps', 'vs'], 50),
    'Data/base.archive': b'RDAR\x0c\0\0\0' + clean(Rng(7).bytes(24)) + glslc([S('vs', 60), S('ps', 61)]),
})

# ---- the single-stage cover: an NVN2 pixel shader's SPH is at its code's start (a Maxwell one's after the 0x30-byte header), so it reads generic inputs 4..7 the Maxwell one does not
def reads(shader, attrs, at):
    """(ctl, code) with the pixel SPH's input map (+0x18, a byte a generic attribute) reading x and y (perspective) of attrs only"""
    ctl, code = shader; code = bytearray(code); code[at + 0x18:at + 0x38] = bytes(0x20)
    for n in attrs: code[at + 0x18 + n] = 0x0a
    return ctl, bytes(code)
make_game('sync153-cover', {
    'Data/cover/static.cache': rdhs_static(['vs', 'ps'], 64, [N2('vs', 64), reads(N2('ps', 65), range(4, 8), 0)]),
    'Data/cover/ps.glslc': glslc([reads(S('ps', 66), range(4), 0x30)]),
    'Data/cover/vs.glslc': glslc([S('vs', 67)]),
})

# ---- .DATNX: raw members only ------------------------------------------------------------------------------------------------------------------------------
def datnx(members):
    d = bytearray(16); rows = bytearray()
    for b in members:
        rows += struct.pack('<QIIII', len(d) if b else 0, 0x12345678, len(b), len(b), 0); d += b + bytes(-len(b) % 16 if b else 0)
    idx = struct.pack('<iI', -1, len(members)) + bytes(rows) + b''.join(u32(0x5eed0000 + i) for i in range(len(members)))
    struct.pack_into('<QQ', d, 0, len(d), len(idx))
    return bytes(d) + idx

def adjacent(st, seed, refl=0):
    ctl, code = program(st, seed)
    return ctl + clean(Rng(seed).bytes(refl)) + code
stray = bytearray(clean(Rng(70).bytes(0x900))); stray[0x40:0x44] = CTL; struct.pack_into('<I', stray, 0x60, 0xffffffff)
make_game('sync153-datnx', {
    'Data/LEGO.DATNX': datnx([clean(Rng(71).bytes(48)) + adjacent('vs', 72) + clean(Rng(73).bytes(20)),
                              glslc([S('vs', 74), S('ps', 75)]),
                              b'',
                              clean(Rng(76).bytes(16)) + adjacent('ps', 77, refl=0x60) + clean(Rng(78).bytes(16)),
                              bytes(stray),
                              adjacent('cs', 79) + glslc([S('ps', 80)]),
                              clean(Rng(81).bytes(64))]),
    'Data/other.datnx': b'not an index' + bytes(20),
})

# ---- Visual Concepts: a 0A index and its numbered stores, entries in main ------------------------------------------------------------------------------
def vc_entry(st, seed, method=8, version=20, bad_crc=False, extra=b''):
    ctl, code = program(st, seed)
    raw = struct.pack('<4I', 0xc69e1ce8, STAGES.index(st), len(ctl), len(code)) + clean(Rng(seed).bytes(8)) + ctl + code
    payload = deflate(raw) if method == 8 else raw
    name = f'{st.upper()}.{0x1234abcd00000000 + seed:016X}.shader'.encode()
    return b'PK\x03\x04' + struct.pack('<HHH4xIIIHH', version, 0, method, zlib.crc32(raw) ^ (1 if bad_crc else 0), len(payload), len(raw), len(name), len(extra)) + name + extra + payload
vc_main = clean(Rng(90).bytes(30)) + vc_entry('vs', 91) + clean(Rng(92).bytes(10)) + vc_entry('ps', 93, extra=b'\x01\0\x04\0abcd')
make_game('sync153-vc', {
    'Data/vc/0A': b'\xbf\xb3\x00\xaa' + clean(Rng(94).bytes(200)),
    'Data/vc/00': clean(Rng(95).bytes(40)) + vc_entry('vs', 96) + vc_entry('ps', 97) + clean(Rng(98).bytes(100)) + vc_entry('vs', 99, version=10) + vc_entry('cs', 100) + clean(Rng(101).bytes(30)),
    'Data/vc/1B': vc_entry('ps', 102) + clean(Rng(103).bytes(8)) + vc_entry('ps', 104, bad_crc=True),
    'Data/vc/0b': vc_entry('vs', 105),   # not a store name: a loose file
}, main_extra=vc_main)

# ---- BL: Data/Shaders/Shader.dat, its XOR tables in main -------------------------------------------------------------------------------------------------
def bl_dat(content, method=zipfile.ZIP_DEFLATED, name='Shader.arc'):
    """→ (Shader.dat, the 32 mask words main holds): a one-member ZIP, XORed with the two tables (the first 15 words, the second 17 from the start the ZIP header gives), shifted 3 bits"""
    b = io.BytesIO()
    with zipfile.ZipFile(b, 'w') as z: z.writestr(zipfile.ZipInfo(name, (2020, 1, 1, 0, 0, 0)), content, compress_type=method)
    zb = bytearray(b.getvalue())
    masks = [(0x9e3779b9 * (i + 1)) & 0xffffffff for i in range(32)]
    w = lambda i: struct.unpack_from('<I', zb, 4 * i)[0]
    second = (w(3) >> 24) & 0x7f
    sh = bytearray(zb)
    for i in range(len(zb) // 4):
        m = masks[(8 + i) % 15]
        if i >= 4: m ^= masks[15 + (second + i - 4) % 17]
        struct.pack_into('<I', sh, 4 * i, w(i) ^ m)
    n = len(sh)
    return bytes(((sh[i - 1] << 5) | (sh[i] >> 3)) & 0xff for i in range(n)), struct.pack('<32I', *masks)
arc = b'ARC\0\0\x01' + clean(Rng(110).bytes(26)) + glslc([S('vs', 111), S('ps', 112)]) + clean(Rng(113).bytes(12)) + glslc([S('cs', 114)])
dat, masks = bl_dat(arc)
make_game('sync153-bl', {'Data/Shaders/Shader.dat': dat, 'Data/x.bin': clean(Rng(115).bytes(64))}, main_extra=clean(Rng(116).bytes(16)) + masks)
dat, masks = bl_dat(b'XRC\0\0\x01' + bytes(40), zipfile.ZIP_STORED)
make_game('err153-bl-arc', {'Data/Shaders/Shader.dat': dat}, main_extra=masks)

# ---- Spelunky 2: the archive embedded in main ------------------------------------------------------------------------------------------------------------
sys.path[:0] = [engine + '/dm/gfx/tools', engine + '/dm/tools']; import spelunky_assets as sa; del sys.path[:2]   # the archive's ChaCha-derived hashes and key streams
def spel_shader(stage, salt, extra=b''):
    code = bytearray(0x100); code[:4] = GFX; struct.pack_into('<I', code, 0x30, (stage << 10) | 2); code[0x80:0x84] = struct.pack('<I', salt)
    ctl = bytearray(0x780); ctl[:4] = CTL; struct.pack_into('<I', ctl, 0x20, 0x780); struct.pack_into('<I', ctl, 0x704, len(code)); ctl[0x40] = salt
    ctl = bytes(ctl) + extra
    return u32(len(code)) + bytes(code) + u32(len(ctl)) + ctl
def spelunky_image(members):
    """members: {path: (zstd flag, member bytes)}. MOD0 at 0x10 pointing at .eh_frame_hdr (0x2100) and .eh_frame (0x2140), two FDEs (0x40 and 0x2000), the archive at 0x80 between them,
    the shader paths at 0x2300"""
    img = bytearray(0x2400)
    m0 = 0x10; img[4:8] = u32(m0); img[m0:m0 + 4] = b'MOD0'
    EHS, EF = 0x2100, 0x2140
    struct.pack_into('<ii', img, m0 + 16, EHS - m0, EF - m0)
    c = bytes([1]) + b'zR\0' + bytes([4, 0x78, 30, 1, 0x1b]); c += bytes((-len(c) - 8) % 4)
    img[EF:EF + 8 + len(c)] = struct.pack('<II', 4 + len(c), 0) + c
    o = EF + 8 + len(c); fdes = []
    for st, ln in [(0x40, 0x20), (0x2000, 0x20)]:
        body = struct.pack('<I', o + 4 - EF) + struct.pack('<i', st - (o + 8)) + struct.pack('<i', ln) + b'\0'; body += bytes((-len(body)) % 4)
        img[o:o + 4 + len(body)] = u32(len(body)) + body; fdes.append((st, o)); o += 4 + len(body)
    img[EHS:EHS + 4] = bytes([1, 0x1b, 0x03, 0x3b]); struct.pack_into('<iI', img, EHS + 4, EF - (EHS + 4), len(fdes))
    for i, (st, f) in enumerate(fdes): struct.pack_into('<ii', img, EHS + 12 + 8 * i, st - EHS, f - EHS)
    spot = 0x2300
    for p in members: img[spot:spot + len(p) + 2] = b'\0' + p + b'\0'; spot += len(p) + 2
    comp = {p: zstd.compress(d) for p, (f, d) in members.items() if f}
    stored = {p: 1 + (len(comp[p]) if f else len(d)) for p, (f, d) in members.items()}
    order = sorted(members); key = 0
    for p in order: key = sa.mix_size(key, stored[p])
    at = 0x80
    for p in order:
        name = sa.transform(p, sa.subkey(key, p, len(p)))
        f, d = members[p]
        payload = sa.transform(comp[p], sa.subkey(key, p, (key + len(comp[p])) & ((1 << 64) - 1))) if f else d
        rec = struct.pack('<II', stored[p], len(name) + 3) + name + b'\0\0\0' + bytes([f]) + payload
        img[at:at + len(rec)] = rec; at += len(rec)
    assert at < 0x2000
    return bytes(img)
P1, P2, P3 = b'spel2:/Data/ShadersNX/b_ps.nvn', b'spel2:/Data/ShadersNX/a_vs.nvn', b'spel2:/Data/ShadersNX/c_ps.nvn'
make_game('sync153-spelunky', {'Data/x.bin': clean(Rng(120).bytes(64))},
          main_text=spelunky_image({P1: (0, spel_shader(5, 7, b'REFL')), P2: (1, spel_shader(1, 9)), P3: (1, spel_shader(5, 11, b'more reflection'))}))
make_game('err153-spel-cut', {'Data/x.bin': clean(Rng(121).bytes(64))}, main_text=spelunky_image({P1: (0, spel_shader(5, 7)[:-1]), P2: (1, spel_shader(1, 9))}))

# ---- main's Tomodachi Life records, compact UE3, KTGL .ZL_, PACx405, big-endian SARC, agl .sharcfb, Double Eleven packs ---------------------------------
tomo = [S('vs', 130), S('ps', 131), S('cs', 132)]
codes, ctls = bytearray(), bytearray()
recs_at = MAIN_EXTRA; codes_at = recs_at + 0x28 * len(tomo) + 0x18
code_off = []
for ctl, code in tomo: code_off.append(codes_at + len(codes)); codes += code + clean(Rng(len(codes)).bytes(0x30))
ctls_at = codes_at + len(codes); ctls_at += -ctls_at % 16
ctl_off = []
for ctl, code in tomo: ctl_off.append(ctls_at + len(ctls)); ctls += ctl + clean(Rng(len(ctls) + 1).bytes(0x20))
recs, rela = bytearray(), []
for i, (ctl, code) in enumerate(tomo):
    r = recs_at + len(recs); recs += struct.pack('<5Q', 0, 0, 0, len(ctl), len(code)); rela += [(r, ctl_off[i]), (r + 8, code_off[i])]
tomo_main = bytes(recs) + clean(Rng(133).bytes(0x18)) + bytes(codes) + bytes(-(codes_at + len(codes)) % 16) + bytes(ctls)

def ue3_compact(st, seed, csz=0x80, ksz=0x40, gsz=0):
    """{u32 region length, u32 metadata length 0x40, u32 0}, the region (first module, c1 constants, an inline second vertex module), the metadata"""
    def module(st, n, s):
        b = bytearray(clean(Rng(s).bytes(n))); struct.pack_into('<I', b, 0, (SPH[st] << 10) | (0x41 if st == 'vs' else 0x61)); return bytes(b)
    region = module(st, csz, seed) + clean(Rng(seed + 1).bytes(ksz)) + (module('vs', gsz, seed + 2) if gsz else b'')
    meta = bytearray(clean(Rng(seed + 3).bytes(0x40))); struct.pack_into('<II', meta, 4, csz, ksz); struct.pack_into('<I', meta, 0x1c, gsz)
    return struct.pack('<III', len(region), len(meta), 0) + region + bytes(meta)

def zl_(d, chunk=0x300):
    parts = [d[i:i + chunk] for i in range(0, len(d), chunk)]
    return u32(len(d)) + b''.join(u32(len(z)) + z for z in (zlib.compress(p, 9) for p in parts)) + u32(0)

def pacx405(blocks):
    """a PACx405 archive: its root (a 405 header with a zero signature, a type tree naming VertexShader, the block table; stored as one chunk of its own length, so not LZ4) and
    blocks [(name or '' for none, bytes, chunk length)], each chunk LZ4 where that is shorter"""
    def chunks(b, n):
        out = []
        for i in range(0, len(b), n):
            p = b[i:i + n]; z = lz4.block.compress(p, store_size=False)
            out.append((z, len(p)) if len(z) < len(p) else (p, len(p)))
        return out
    trees = b'\x01\0\0\0' + b'VertexShader\0PixelShader\0' + bytes(7)
    nb = len(blocks); tab = 0x30 + len(trees) + 0x10
    root = bytearray(b'\0\0\0\x00405L' + bytes(8) + bytes(0x20)) + trees + bytes(0x10) + bytes(0x20 * nb)
    file_chunks = [chunks(b, n) for _, b, n in blocks]
    cptrs, names = [], []
    for ck in file_chunks: cptrs.append(len(root)); root += b''.join(struct.pack('<II', len(z), u) for z, u in ck)
    for nm, _, _ in blocks: names.append(len(root) if nm else 0); root += (nm.encode() + b'\0') if nm else b''
    info = 0x10 + sum(0x20 + 8 * len(ck) for ck in file_chunks)
    struct.pack_into('<II', root, 0x10, len(trees), info); struct.pack_into('<QQ', root, 0x30 + len(trees), nb, tab)
    hdr = bytearray(b'PACx405L' + bytes(8) + bytes(0x20)) + u32(1) + struct.pack('<II', len(root), len(root))
    roff = len(hdr); data = bytearray(hdr) + bytes(len(root))
    for i, ck in enumerate(file_chunks):
        off = len(data)
        for z, _ in ck: data += z
        struct.pack_into('<QIIIIQ', root, tab + 0x20 * i, names[i], sum(len(z) for z, _ in ck), len(blocks[i][1]), off, len(ck), cptrs[i])
    data[roff:roff + len(root)] = root
    struct.pack_into('<III4xII', data, 0x10, roff, len(root), len(root), 0, 4 + 8)
    return bytes(data)

def d11_pack(members):
    """members [(bytes, how: 'zlib' / 'raw' (stored length 0)), or an index row as it is]; → (data file, index)"""
    d, rows = bytearray(), []
    for i, m in enumerate(members):
        if isinstance(m, tuple) and len(m) == 4: rows.append(m); continue
        b, how = m
        s = zlib.compress(b, 9) if how == 'zlib' else b
        rows.append((len(b), len(s) if how == 'zlib' else 0, len(d), 0xd1100000 + i)); d += s
    return bytes(d), struct.pack('<3I', 3, 0, len(rows)) + b''.join(struct.pack('<4I', *r) for r in rows)

sharcfb = bytearray(b'BAHS' + bytes(4) + bytes(4)) + clean(Rng(140).bytes(0x74)); struct.pack_into('<I', sharcfb, 8, len(sharcfb)); struct.pack_into('<II', sharcfb, 0x18, 0x10000, 0x10000)
pkd, pki = d11_pack([(glslc([S('vs', 150), S('ps', 151)]), 'zlib'), (clean(Rng(152).bytes(8)), 'raw'), (bnsh([{'vs': S('vs', 153), 'ps': S('ps', 154)}]), 'raw'),
                     (0, 0, 0, 0xd11000ff), (glslc([S('cs', 155)]), 'raw'), (clean(Rng(156).bytes(300)), 'zlib')])
pkd_rows = struct.unpack_from('<4I', pki, 12 + 16 * 2)
pki += struct.pack('<4I', *pkd_rows[:3], 0xd11000aa); pki = pki[:8] + u32(len(pki[12:]) // 16) + pki[12:]   # the BNSH member listed twice
make_game('sync153-misc', {
    'Data/GlobalShaderCache-BM.bin': b'BMSG' + bytes(12) + ue3_compact('vs', 160) + clean(Rng(161).bytes(5)) + ue3_compact('ps', 162, csz=0xd0, ksz=0x100)
                                     + ue3_compact('vs', 163, gsz=0x60) + ue3_compact('ps', 164, csz=0xe0) + clean(Rng(165).bytes(20)),
    'Data/STAGE/s02.pktf.ZL_': zl_(glslc([S('ps', 179)]) + clean(Rng(180).bytes(30))),
    'Data/STAGE/s01.pktf.ZL_': zl_(clean(Rng(166).bytes(40)) + glslc([S('vs', 167), S('ps', 168)]) + bnsh([{'vs': S('vs', 169), 'ps': S('ps', 170)}])),
    'Data/raw/NeedleShader.pac': pacx405([('VertexShader', bnsh([{'vs': S('vs', 171)}, {'vs': S('vs', 172), 'ps': S('ps', 173)}]), 0x400), ('', bnsh([{'cs': S('cs', 174)}]), 0x10000)]),
    'Data/Layout/be.sarc': sarc([('shader/a.bnsh', bnsh([{'vs': S('vs', 175), 'ps': S('ps', 176)}])), ('t.bin', clean(Rng(177).bytes(40))), ('b.bnsh', bnsh([{'cs': S('cs', 178)}]))], be=True),
    'Data/agl/default.sharcfb': bytes(sharcfb),
    'Data/agl/default.sharcfb2': bytes(sharcfb),
    'Data/d11extra/langselect.pkdswitch': pkd,
    'Data/d11extra/langselect.pkiswitch': pki,
}, main_extra=tomo_main, rela=rela)
